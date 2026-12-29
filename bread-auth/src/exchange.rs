//! Hands a password to the keyring over the bus without showing it there, as
//! GNOME's `GcrSecretExchange` does: `sx-aes-1`.

use std::collections::HashMap;

use anyhow::{Context, Result, ensure};
use base64::prelude::*;
use hkdf::Hkdf;
use num_bigint_dig::BigUint;
use oo7::{Key, crypto};
use sha2::Sha256;
use zeroize::Zeroizing;

const PROTOCOL: &str = "[sx-aes-1]";
/// The 1536 bit group of RFC 3526.
const PRIME: &[u8] = b"FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7EDEE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF0598DA48361C55D39A69163FA8FD24CF5F83655D23DCA3AD961C62F356208552BB9ED529077096966D670C354E4ABC9804F1746C08CA237327FFFFFFFFFFFFFFFF";
const PRIME_BYTES: usize = 192;

fn prime() -> BigUint {
    BigUint::parse_bytes(PRIME, 16).expect("a number")
}

fn read(exchange: &str) -> Option<HashMap<&str, Vec<u8>>> {
    let mut lines = exchange.lines();
    lines.find(|l| *l == PROTOCOL)?;
    let pairs = lines.filter(|l| !l.is_empty()).map(|line| {
        let (name, value) = line.split_once('=')?;
        Some((name, BASE64_STANDARD.decode(value).ok()?))
    });
    pairs.collect()
}

fn shared_key(private: &Key, theirs: &[u8]) -> Result<Key> {
    let (prime, one) = (prime(), BigUint::from(1u8));
    let theirs = BigUint::from_bytes_be(theirs);
    // These would make a key that anybody could guess.
    ensure!(theirs > one && theirs < &prime - &one, "not a public key");
    let private = BigUint::from_bytes_be(private.as_ref());
    let secret = Zeroizing::new(theirs.modpow(&private, &prime).to_bytes_be());
    let mut padded = Zeroizing::new(vec![0; PRIME_BYTES - secret.len()]);
    padded.extend_from_slice(&secret);
    let mut key = Zeroizing::new(vec![0; 16]);
    Hkdf::<Sha256>::new(None, &padded)
        .expand(&[], &mut key)
        .ok()
        .context("no key")?;
    Ok(Key::new(key.to_vec()))
}

/// The answer to `exchange`, with the password in it.
pub fn seal(exchange: &str, password: &str) -> Result<String> {
    let said = read(exchange).context("the keyring sent something odd")?;
    let theirs = said.get("public").context("no public key")?;
    let private = Key::generate_private_key()?;
    let number = BigUint::from_bytes_be(private.as_ref());
    let public = BigUint::from(2u8).modpow(&number, &prime()).to_bytes_be();
    let key = shared_key(&private, theirs)?;
    let iv = crypto::generate_iv()?;
    let secret = crypto::encrypt(password, &key, &iv)?;
    let line = |name, bytes: &[u8]| format!("{name}={}\n", BASE64_STANDARD.encode(bytes));
    Ok(format!(
        "{PROTOCOL}\n{}{}{}",
        line("public", &public),
        line("secret", &secret),
        line("iv", &iv)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_other_side_can_read_it() {
        for password in ["", "hunter2", "sixteen letters!", "päss wörd"] {
            let private = Key::generate_private_key().unwrap();
            let number = BigUint::from_bytes_be(private.as_ref());
            let public = BigUint::from(2u8).modpow(&number, &prime()).to_bytes_be();
            let hello = format!("{PROTOCOL}\npublic={}", BASE64_STANDARD.encode(public));
            let sealed = seal(&hello, password).unwrap();
            assert!(password.is_empty() || !sealed.contains(password));
            let said = read(&sealed).unwrap();
            let key = shared_key(&private, &said["public"]).unwrap();
            let open = crypto::decrypt(&said["secret"], &key, &said["iv"]).unwrap();
            assert_eq!(open.as_slice(), password.as_bytes());
        }
    }

    #[test]
    fn guessable_keys_are_refused() {
        let last = (prime() - BigUint::from(1u8)).to_bytes_be();
        for bad in [vec![0], vec![1], last, prime().to_bytes_be()] {
            let hello = format!("{PROTOCOL}\npublic={}", BASE64_STANDARD.encode(bad));
            assert!(seal(&hello, "x").is_err());
        }
        assert!(seal("nonsense", "x").is_err());
    }
}
