// SPDX-License-Identifier: AGPL-3.0-or-later
//
// The renderer half of the desktop bridge. It recreates the `window.electron`
// object the Electron preload exposed, on top of wry's `window.ipc` channel.
// The host answers invokes with `__fluxerHost.settle(id, ok, value)` and
// pushes events with `__fluxerHost.emit(channel, args)`.
//
// `__FLUXER_BOOT__` is replaced by the host with a JSON object.
(() => {
	'use strict';
	if (window.__fluxerHost !== undefined) return;
	if (window.location.protocol !== 'fluxer-app:' || window.location.host !== 'app') return;
	if (window.top !== window) return;

	const boot = __FLUXER_BOOT__;
	const ipc = window.ipc;
	const post = (message) => ipc.postMessage(JSON.stringify(message));

	const pending = new Map();
	const listeners = new Map();
	let sequence = 0;

	// Binary arguments cross the JSON channel as base64.
	const encodeBytes = (bytes) => {
		let binary = '';
		for (let i = 0; i < bytes.length; i += 0x8000) {
			binary += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
		}
		return {__fluxerBytes: btoa(binary)};
	};
	const encode = (value, depth = 0) => {
		if (value instanceof ArrayBuffer) return encodeBytes(new Uint8Array(value));
		if (ArrayBuffer.isView(value)) return encodeBytes(new Uint8Array(value.buffer, value.byteOffset, value.byteLength));
		if (depth > 8 || value === null || typeof value !== 'object') return value;
		if (Array.isArray(value)) return value.map((item) => encode(item, depth + 1));
		const out = {};
		for (const [key, item] of Object.entries(value)) out[key] = encode(item, depth + 1);
		return out;
	};

	const invoke = (channel, ...args) =>
		new Promise((resolve, reject) => {
			const id = ++sequence;
			pending.set(id, {resolve, reject});
			try {
				post({kind: 'invoke', id, channel, args: encode(args)});
			} catch (error) {
				pending.delete(id);
				reject(error);
			}
		});

	const send = (channel, ...args) => {
		try {
			post({kind: 'send', channel, args: encode(args)});
		} catch {}
	};

	const on = (channel, callback) => {
		let set = listeners.get(channel);
		if (set === undefined) {
			set = new Set();
			listeners.set(channel, set);
		}
		const handler = (args) => callback(...args);
		set.add(handler);
		return () => {
			set.delete(handler);
		};
	};

	const dispatch = (channel, args) => {
		const set = listeners.get(channel);
		if (set === undefined) return;
		for (const handler of Array.from(set)) {
			try {
				handler(args);
			} catch (error) {
				console.error(`[desktop bridge] ${channel} listener failed`, error);
			}
		}
	};

	Object.defineProperty(window, '__fluxerHost', {
		value: Object.freeze({
			settle(id, ok, value) {
				const request = pending.get(id);
				if (request === undefined) return;
				pending.delete(id);
				if (ok) {
					request.resolve(value);
				} else {
					const error = new Error(typeof value === 'string' ? value : 'The desktop shell refused the request');
					request.reject(error);
				}
			},
			emit(channel, args) {
				dispatch(channel, Array.isArray(args) ? args : []);
			},
		}),
	});

	const I = (channel) => (...args) => invoke(channel, ...args);
	const S = (channel) => (...args) => send(channel, ...args);
	const L = (channel) => (callback) => on(channel, callback);
	const resolved = (value) => () => Promise.resolve(value);
	const unsubscribeNoop = () => () => {};

	// Startup document classes, as the Electron preload sets them.
	const withRoot = (callback) => {
		if (document.documentElement) {
			callback(document.documentElement);
			return;
		}
		const observer = new MutationObserver(() => {
			if (document.documentElement) {
				observer.disconnect();
				callback(document.documentElement);
			}
		});
		observer.observe(document, {childList: true});
	};
	withRoot((root) => {
		root.classList.remove('platform-web', 'platform-macos', 'platform-windows', 'platform-unknown');
		root.classList.add('platform-native', 'platform-linux');
		root.classList.toggle('allow-transparency', boot.activeAllowTransparency === true);
		root.classList.toggle('native-system-titlebar', boot.activeUseNativeTitleBar === true);
		root.style.setProperty('--native-titlebar-height', boot.activeUseNativeTitleBar ? '0px' : '32px');
	});

	// WebKitGTK ignores `-webkit-app-region`, so the custom title bar is
	// made draggable here: a primary press on the bar (outside its buttons)
	// starts a window move, and a double click toggles maximise.
	if (!boot.activeUseNativeTitleBar) {
		const TITLEBAR = '.fluxer-native-titlebar, [data-native-titlebar], [data-fluxer-titlebar]';
		const INTERACTIVE = 'button, a, input, textarea, select, [role="button"], [role="menuitem"], [contenteditable="true"], [data-no-drag]';
		const inTitlebar = (target) =>
			target instanceof Element && target.closest(TITLEBAR) !== null && target.closest(INTERACTIVE) === null;
		window.addEventListener(
			'mousedown',
			(event) => {
				if (event.button !== 0 || !inTitlebar(event.target)) return;
				if (event.detail === 2) {
					send('window-maximize');
				} else {
					send('window-drag');
				}
			},
			true,
		);
	}

	// The Electron shell routes these accelerators through its menu.
	window.addEventListener(
		'keydown',
		(event) => {
			if (!(event.ctrlKey || event.metaKey) || event.altKey) return;
			if (event.key === '=' || event.key === '+') {
				dispatch('zoom-in', []);
			} else if (event.key === '-' || event.key === '_') {
				dispatch('zoom-out', []);
			} else if (event.key === '0') {
				dispatch('zoom-reset', []);
			} else if (event.key === ',') {
				dispatch('open-settings', []);
			} else {
				return;
			}
			event.preventDefault();
		},
		true,
	);

	const reportPrebootTheme = () => {
		try {
			const theme = window.localStorage.getItem('theme');
			if (theme) send('desktop-preboot-theme:report', theme);
		} catch {}
	};
	window.addEventListener('pagehide', reportPrebootTheme);
	document.addEventListener('visibilitychange', () => {
		if (document.visibilityState === 'hidden') reportPrebootTheme();
	});

	let firstContentPainted = false;
	const notifyFirstContentPainted = (view) => {
		if (firstContentPainted) return;
		firstContentPainted = true;
		const signal = () => send('desktop-window:first-content-painted');
		if (view === 'restored') {
			signal();
		} else {
			requestAnimationFrame(() => requestAnimationFrame(signal));
		}
	};

	const bootStateFlushHandlers = new Set();
	const unavailableAccountEngineError = () =>
		Promise.reject(
			Object.freeze({
				name: 'AccountEngineRequestError',
				code: 'UNAVAILABLE',
				message: 'The account engine is not available in this desktop shell',
			}),
		);

	const gatewayUnavailable = () =>
		Promise.reject(new Error('The native gateway transport is unavailable in this desktop shell'));

	const api = {
		platform: 'linux',
		buildChannel: boot.buildChannel,
		localDevelopmentInstanceUrl: boot.localDevelopmentInstanceUrl,
		capabilities: Object.freeze({appStore: boot.appStore === true, gatewaySocket: false}),
		offlineBuild: boot.offlineBuild === true,
		desktopShell: 'rust',

		desktopAccounts: Object.freeze({
			getAll: I('desktop-accounts:get-all'),
			get: I('desktop-accounts:get'),
			upsert: I('desktop-accounts:upsert'),
			compareAndSwap: I('desktop-accounts:compare-and-swap'),
			delete: I('desktop-accounts:delete'),
			import: I('desktop-accounts:import'),
			prune: I('desktop-accounts:prune'),
		}),
		desktopStorage: Object.freeze({
			getStatus: I('desktop-storage:get-status'),
			load: I('desktop-storage:load'),
			get: I('desktop-storage:get'),
			set: I('desktop-storage:set'),
			delete: I('desktop-storage:delete'),
			clearAllForScope: I('desktop-storage:clear-all-for-scope'),
			clearAllExcept: (keys) => invoke('desktop-storage:clear-all-except', [...keys]),
			setMany: (writes) => invoke('desktop-storage:set-many', [...writes]),
			import: (request) =>
				invoke('desktop-storage:import', {entries: [...request.entries], marker: request.marker ?? null}),
			getMarker: I('desktop-storage:get-marker'),
			setMarker: I('desktop-storage:set-marker'),
		}),
		desktopKnownInstances: Object.freeze({
			getAll: I('desktop-known-instances:get-all'),
			upsert: I('desktop-known-instances:upsert'),
			delete: I('desktop-known-instances:delete'),
		}),

		desktopLegacyHarvest: Object.freeze({
			read: resolved(null),
			markReplanted: resolved(undefined),
			discard: resolved(undefined),
		}),
		desktopModules: Object.freeze({
			ensure: (module) => Promise.resolve({module, status: 'unavailable'}),
			confirmLaunch: resolved(undefined),
		}),
		desktopUpdate: Object.freeze({
			state: resolved({available: false}),
			start: resolved(undefined),
			onStateChanged: unsubscribeNoop,
		}),
		desktopRuntimeConfig: Object.freeze({
			initialInput: I('desktop-runtime-config:initial-input'),
			resolve: I('desktop-runtime-config:resolve'),
			cancelResolution: I('desktop-runtime-config:cancel-resolution'),
			prepare: I('desktop-runtime-config:prepare'),
			commit: I('desktop-runtime-config:commit'),
			abort: I('desktop-runtime-config:abort'),
			finalize: I('desktop-runtime-config:finalize'),
			rollback: I('desktop-runtime-config:rollback'),
			deactivate: I('desktop-runtime-config:deactivate'),
		}),
		localAppUpload: Object.freeze({
			subscribe: (listener) => on('desktop-local-app-upload:progress', listener),
		}),
		desktopHandoff: Object.freeze({
			initiate: I('desktop-handoff:initiate'),
			status: I('desktop-handoff:status'),
		}),
		nativeGatewayTransport: Object.freeze({
			isAvailable: false,
			create: gatewayUnavailable,
			sendText: gatewayUnavailable,
			sendBinary: gatewayUnavailable,
			close: gatewayUnavailable,
			dispose: gatewayUnavailable,
			onEvent: unsubscribeNoop,
		}),
		accountEngine: Object.freeze({
			isAvailable: false,
			request: unavailableAccountEngineError,
			onEvent: unsubscribeNoop,
			provideAccounts: resolved(false),
		}),
		otherPlatformTemplate: Object.freeze({
			fetch: I('desktop-other-platform-template:fetch'),
		}),
		bootState: Object.freeze({
			read: resolved({status: 'unavailable'}),
			issueWriteToken: resolved(null),
			write: resolved('unavailable'),
			clear: resolved(undefined),
			captureFrame: resolved({status: 'unavailable'}),
			onFlushRequested: (handler) => {
				bootStateFlushHandlers.add(handler);
				return () => bootStateFlushHandlers.delete(handler);
			},
		}),

		reportLastRoute: S('desktop-last-route:report'),
		setApiAttachmentAuthorization: (apiEndpoint, token) =>
			invoke('desktop-api-attachment-authorization:set', {apiEndpoint, token}),
		reportInstanceProductName: (instanceKey, productName) =>
			send('desktop-instance-product-name:report', {instanceKey, productName}),
		notifyFirstContentPainted,
		getDesktopInfo: I('get-desktop-info'),
		getGpuInfo: I('get-gpu-info'),
		getAppMetrics: I('get-app-metrics'),
		getSystemIdleTimeMs: I('system-idle-time-ms'),
		getDesktopWindowBehaviorSettings: I('desktop-window-behavior-get'),
		setDesktopWindowBehaviorSettings: I('desktop-window-behavior-set'),
		getDesktopWindowBehaviorPendingRestart: I('desktop-window-behavior-pending-restart'),
		desktopAppRelaunch: I('desktop-app-relaunch'),
		pickThemeLocalFiles: I('theme-local-files-pick'),
		readThemeLocalFiles: I('theme-local-files-read'),
		clearThemeLocalFiles: I('theme-local-files-clear'),
		importThemeDirectory: I('theme-directory-import'),
		pickThemeLinkedFiles: I('theme-linked-files-pick'),
		watchThemeLinkedFiles: I('theme-linked-files-watch'),
		onThemeLinkedFileChange: L('theme-linked-file-changed'),
		importThemeFolder: I('theme-folder-import'),
		watchThemeFolders: I('theme-folders-watch'),
		removeThemeFolder: I('theme-folder-remove'),
		onThemeFolderChange: L('theme-folder-changed'),
		themeFolderWatch: true,
		cacheVoiceBackgroundMedia: I('voice-background-media-cache:write'),
		readVoiceBackgroundMedia: I('voice-background-media-cache:read'),
		deleteVoiceBackgroundMedia: I('voice-background-media-cache:delete'),
		getDesktopTroubleshootingSettings: I('desktop-troubleshooting-get'),
		setDesktopDisableHardwareAcceleration: I('desktop-troubleshooting-set-disable-hardware-acceleration'),
		setDesktopDisableModuleUpdates: I('desktop-troubleshooting-set-disable-module-updates'),
		onUpdaterEvent: L('updater-event'),
		updaterCheck: I('updater-check'),
		windowMinimize: S('window-minimize'),
		windowMaximize: S('window-maximize'),
		windowClose: S('window-close'),
		windowIsMaximized: I('window-is-maximized'),
		windowIsShown: I('window-is-shown'),
		onWindowShownChange: L('window-shown-change'),
		onDownloadsChanged: L('downloads-changed'),
		downloadsList: I('downloads-list'),
		downloadCancel: S('download-cancel'),
		downloadOpen: S('download-open'),
		downloadReveal: S('download-reveal'),
		downloadDismiss: S('download-dismiss'),
		downloadsClear: S('downloads-clear'),
		popoutSetAlwaysOnTop: resolved(false),
		popoutFocus: resolved(false),
		cssEditorWindow: false,
		openVoiceDebugEventSinkPopout: resolved(undefined),
		appendVoiceDebugEventSinkEntries: () => {},
		setVoiceDebugEventSinkStatsHtml: () => {},
		onWindowLiveResizeChange: unsubscribeNoop,
		onWindowMaximizeChange: L('window-maximize-change'),
		openExternal: I('open-external'),
		clipboardWriteText: I('clipboard-write-text'),
		clipboardReadText: I('clipboard-read-text'),
		clipboardWriteFile: I('clipboard-write-file'),
		pasteFromClipboard: () => {
			try {
				document.execCommand('paste');
			} catch {}
			return Promise.resolve();
		},
		onDeepLink: L('deep-link'),
		getInitialDeepLink: I('get-initial-deep-link'),
		autostartEnable: I('autostart-enable'),
		autostartDisable: I('autostart-disable'),
		autostartIsEnabled: I('autostart-is-enabled'),
		autostartIsInitialized: I('autostart-is-initialized'),
		autostartMarkInitialized: I('autostart-mark-initialized'),
		checkMediaAccess: resolved('granted'),
		requestMediaAccess: resolved(true),
		openMediaAccessSettings: resolved(undefined),
		openInputMonitoringSettings: resolved(undefined),
		getInputMonitoringPermissionStatus: resolved('unsupported'),
		requestInputMonitoringPermission: resolved('unsupported'),
		getScreenRecordingPermissionStatus: resolved('granted'),
		requestScreenRecordingPermission: resolved('granted'),
		downloadFile: (url, defaultPath, sha256) => invoke('download-file', {url, defaultPath, sha256}),
		passkeyIsSupported: resolved(false),
		passkeySupportsPhone: resolved(false),
		passkeyAuthenticate: () => Promise.reject(new Error('Passkeys are not supported by this desktop shell')),
		passkeyRegister: () => Promise.reject(new Error('Passkeys are not supported by this desktop shell')),
		getDesktopSources: resolved([]),
		onDisplayMediaRequested: unsubscribeNoop,
		onDisplayMediaPortalEmpty: unsubscribeNoop,
		selectDisplayMediaSource: () => {},
		setDisplayMediaPortalPreference: resolved(undefined),
		showNotification: I('show-notification'),
		shouldPlayNotificationSound: I('notification-sound-allowed'),
		getStreamerModeCaptureAppStatus: resolved({detected: false, processes: []}),
		closeNotification: S('close-notification'),
		closeNotifications: S('close-notifications'),
		onNotificationClick: L('notification-click'),
		setBadgeCount: S('set-badge-count'),
		setUnreadBadge: S('set-unread-badge'),
		setNativeLocale: (locale, strings) => send('native-locale-set', {locale, strings}),
		flashFrame: (persistent) => send('window-flash', persistent === true),
		stopFlashFrame: S('window-stop-flash'),
		setTaskbarProgress: (fraction, mode) => send('taskbar-progress-set', {fraction, mode: mode ?? 'normal'}),
		onJumpListNewDm: unsubscribeNoop,
		setZoomFactor: S('set-zoom-factor'),
		getAccessibilitySupportEnabled: resolved(false),
		getSystemLocale: I('system-locale-get'),
		onAccessibilitySupportChanged: unsubscribeNoop,
		getLinuxAppearance: I('linux-appearance-get'),
		setPrebootTheme: S('desktop-preboot-theme:report'),
		onLinuxAppearanceChanged: L('linux-appearance-changed'),
		onZoomIn: L('zoom-in'),
		onZoomOut: L('zoom-out'),
		onZoomReset: L('zoom-reset'),
		onOpenSettings: L('open-settings'),
		setTrayRuntimeState: S('tray-runtime-state-update'),
		setDirectMessagesAvailable: S('direct-messages-availability-set'),
		acquireStreamingPriority: () => {},
		releaseStreamingPriority: () => {},
		getStreamingPriorityDiagnostics: resolved({}),
		onTrayAction: L('tray-action'),
		globalKeyHookStart: resolved(false),
		globalKeyHookStop: resolved(undefined),
		checkInputMonitoringAccess: resolved(false),
		globalKeyHookRegister: resolved(undefined),
		globalKeyHookUnregister: resolved(undefined),
		globalKeyHookUnregisterAll: resolved(undefined),
		linuxEvdevStatus: resolved({
			supported: false,
			hasAccess: false,
			canPrompt: false,
			sandboxed: false,
			username: null,
			totalEventDevices: 0,
			readableEventDevices: 0,
			inInputGroup: false,
		}),
		onGlobalKeyEvent: unsubscribeNoop,
		onGlobalMouseEvent: unsubscribeNoop,
		onGlobalKeybindTriggered: unsubscribeNoop,
		globalShortcuts: Object.freeze({
			sync: resolved(undefined),
			setPaused: resolved(undefined),
			getStatus: I('global-shortcuts:get-status'),
			onStatus: unsubscribeNoop,
			onEvent: unsubscribeNoop,
			setUp: I('global-shortcuts:get-status'),
			recheck: I('global-shortcuts:get-status'),
			configure: resolved(undefined),
			setDirectInputEnabled: I('global-shortcuts:get-status'),
			startCapture: resolved(null),
			stopCapture: resolved(undefined),
			onCapture: unsubscribeNoop,
		}),
		spellcheckSetState: I('spellcheck-set-state'),
		spellcheckGetAvailableLanguages: I('spellcheck-get-available-languages'),
		spellcheckGetBundledDictionaries: resolved([]),
		onSpellcheckEngineResolved: L('spellcheck-engine-resolved'),
		onSpellcheckStateChanged: L('spellcheck-state-changed'),
		onTextareaContextMenu: unsubscribeNoop,
		spellcheckReplaceMisspelling: resolved(undefined),
		spellcheckAddWordToDictionary: resolved(undefined),
		virtmic: Object.freeze({
			getAvailability: resolved({available: false, reason: 'addon-not-installed'}),
			listTargets: resolved({ok: false, availability: {available: false, reason: 'addon-not-installed'}}),
			stop: resolved(undefined),
		}),
		nativeAudio: Object.freeze({
			getAvailability: resolved({available: false, reason: 'addon-not-installed'}),
			listAudibleApplications: resolved([]),
			resolveAudioRootPidForSource: resolved(null),
			start: () => Promise.reject(new Error('Native audio capture is not available in this desktop shell')),
			setRule: resolved(false),
			listPlaybackDevices: resolved([]),
			setWinEndpoints: resolved(false),
			stop: resolved(undefined),
			onFrame: unsubscribeNoop,
			onEnd: unsubscribeNoop,
		}),
		nativeScreenCapture: Object.freeze({
			onLifecycleEvent: unsubscribeNoop,
		}),
		voiceEngine: Object.freeze({
			getHardwareEncoderCapabilities: resolved({
				available: false,
				backend: 'none',
				codecs: [],
				zeroCopy: false,
				nativeInputs: [],
				reason: 'unsupported-shell',
			}),
		}),
	};

	Object.defineProperty(window, 'electron', {value: Object.freeze(api), enumerable: true});
})();
