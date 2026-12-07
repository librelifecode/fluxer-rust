// SPDX-License-Identifier: AGPL-3.0-or-later

//! Solves the server's ALTCHA proof-of-work challenge (altcha-lib v2,
//! `PBKDF2/SHA-*`): find the counter whose derived key starts with the
//! advertised prefix. Runs on every core, like the web app's workers.

use anyhow::{Result, anyhow, bail};
use base64::Engine;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const SOLVE_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Clone, Copy)]
enum Hash {
    Sha256,
    Sha384,
    Sha512,
}

struct Parameters {
    hash: Hash,
    nonce: Vec<u8>,
    salt: Vec<u8>,
    cost: u32,
    key_length: usize,
    prefix_hex: String,
}

fn parse(challenge: &Value) -> Result<Parameters> {
    let p = challenge.get("parameters").ok_or_else(|| anyhow!("the captcha challenge has no parameters"))?;
    let text = |name: &str| p.get(name).and_then(Value::as_str).ok_or_else(|| anyhow!("captcha parameter {name} is missing"));
    let hash = match text("algorithm")? {
        "PBKDF2/SHA-256" => Hash::Sha256,
        "PBKDF2/SHA-384" => Hash::Sha384,
        "PBKDF2/SHA-512" => Hash::Sha512,
        other => bail!("unsupported captcha algorithm {other}"),
    };
    let cost = p.get("cost").and_then(Value::as_u64).ok_or_else(|| anyhow!("captcha cost is missing"))?;
    let prefix_hex = text("keyPrefix")?.to_ascii_lowercase();
    if prefix_hex.is_empty() || !prefix_hex.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("the captcha key prefix is not hex");
    }
    Ok(Parameters {
        hash,
        nonce: hex::decode(text("nonce")?)?,
        salt: hex::decode(text("salt")?)?,
        cost: u32::try_from(cost)?,
        key_length: p.get("keyLength").and_then(Value::as_u64).unwrap_or(32) as usize,
        prefix_hex,
    })
}

fn derive(params: &Parameters, password: &[u8], out: &mut [u8]) {
    match params.hash {
        Hash::Sha256 => pbkdf2::pbkdf2_hmac::<sha2::Sha256>(password, &params.salt, params.cost, out),
        Hash::Sha384 => pbkdf2::pbkdf2_hmac::<sha2::Sha384>(password, &params.salt, params.cost, out),
        Hash::Sha512 => pbkdf2::pbkdf2_hmac::<sha2::Sha512>(password, &params.salt, params.cost, out),
    }
}

fn matches_prefix(key: &[u8], prefix_hex: &str) -> bool {
    hex::encode(key).starts_with(prefix_hex)
}

/// Returns the `X-Captcha-Token` value for `challenge` (the
/// `altcha_challenge` object from a `CAPTCHA_REQUIRED` error).
pub fn solve(challenge: &Value) -> Result<String> {
    let params = Arc::new(parse(challenge)?);
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).min(16) as u32;
    let found = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    let (sender, receiver) = std::sync::mpsc::channel();
    for start in 0..threads {
        let params = Arc::clone(&params);
        let found = Arc::clone(&found);
        let sender = sender.clone();
        std::thread::spawn(move || {
            let mut password = params.nonce.clone();
            password.extend_from_slice(&[0; 4]);
            let at = params.nonce.len();
            let mut key = vec![0u8; params.key_length];
            let mut counter = start;
            while !found.load(Ordering::Relaxed) && started.elapsed() < SOLVE_TIMEOUT {
                password[at..].copy_from_slice(&counter.to_be_bytes());
                derive(&params, &password, &mut key);
                if matches_prefix(&key, &params.prefix_hex) {
                    found.store(true, Ordering::Relaxed);
                    let _ = sender.send((counter, hex::encode(&key)));
                    return;
                }
                counter = match counter.checked_add(threads) {
                    Some(next) => next,
                    None => return,
                };
            }
        });
    }
    drop(sender);
    let (counter, derived_key) = receiver.recv().map_err(|_| anyhow!("the captcha could not be solved in time"))?;
    let token = json!({
        "challenge": {
            "parameters": challenge["parameters"],
            "signature": challenge["signature"],
        },
        "solution": {
            "counter": counter,
            "derivedKey": derived_key,
            "time": started.elapsed().as_millis() as u64,
        },
    });
    Ok(base64::engine::general_purpose::STANDARD.encode(token.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a challenge the way altcha-lib's deterministic mode does: derive
    /// the key for a known counter and publish its first bytes as the prefix.
    fn challenge_for(counter: u32) -> Value {
        let params = Parameters {
            hash: Hash::Sha256,
            nonce: vec![1, 2, 3, 4],
            salt: vec![9, 8, 7, 6],
            cost: 10,
            key_length: 32,
            prefix_hex: String::new(),
        };
        let mut password = params.nonce.clone();
        password.extend_from_slice(&counter.to_be_bytes());
        let mut key = [0u8; 32];
        derive(&params, &password, &mut key);
        json!({
            "parameters": {
                "algorithm": "PBKDF2/SHA-256",
                "nonce": "01020304",
                "salt": "09080706",
                "cost": 10,
                "keyLength": 32,
                "keyPrefix": hex::encode(&key[..2]),
            },
            "signature": "abcd",
        })
    }

    #[test]
    fn finds_a_matching_counter() {
        let challenge = challenge_for(5000);
        let token = solve(&challenge).expect("solved");
        let decoded: Value =
            serde_json::from_slice(&base64::engine::general_purpose::STANDARD.decode(token).unwrap()).unwrap();
        let derived = decoded["solution"]["derivedKey"].as_str().unwrap();
        assert!(derived.starts_with(challenge["parameters"]["keyPrefix"].as_str().unwrap()));
        assert_eq!(decoded["challenge"]["signature"], "abcd");
    }
}
