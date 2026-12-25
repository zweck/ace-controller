//! Bind the complete SDP (including DTLS fingerprints) to the QR or the
//! enrolled device. The rendezvous service never receives these keys.
use anyhow::{Result, anyhow, ensure};
use ring::{
    aead, hkdf, hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};

pub(super) fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow!("Random source unavailable"))?;
    Ok(bytes)
}

pub(super) fn token() -> Result<String> {
    Ok(hex::encode(random::<16>()?))
}

pub(super) fn valid_id(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) struct Identity(hmac::Key);
impl Identity {
    pub fn new(seed: &[u8; 32]) -> Self {
        Self(hmac::Key::new(hmac::HMAC_SHA256, seed))
    }
    pub fn key(&self, origin: &str, kind: &str, id: &str) -> [u8; 32] {
        let input = format!("ace-link/v1|{origin}|{kind}|{id}");
        hmac::sign(&self.0, input.as_bytes())
            .as_ref()
            .try_into()
            .expect("SHA256")
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Packet {
    pub kind: String,
    pub id: String,
    pub request: String,
    pub body: String,
}

impl Packet {
    pub fn valid(&self) -> bool {
        matches!(self.kind.as_str(), "invite" | "device")
            && valid_id(&self.id, 32)
            && valid_id(&self.request, 32)
            && (56..=49152).contains(&self.body.len())
    }

    fn cipher(
        &self,
        origin: &str,
        room: &str,
        epoch: &str,
        key: &[u8; 32],
        role: &str,
    ) -> Result<aead::LessSafeKey> {
        let info = format!(
            "ace-link/v1|{origin}|{room}|{}|{}|{}|{role}",
            self.kind, self.id, self.request
        );
        let salt = hkdf::Salt::new(hkdf::HKDF_SHA256, epoch.as_bytes());
        let prk = salt.extract(key);
        let parts = [info.as_bytes()];
        let okm = prk
            .expand(&parts, &aead::AES_256_GCM)
            .map_err(|_| anyhow!("Invalid key"))?;
        Ok(aead::LessSafeKey::new(okm.into()))
    }

    pub fn offer(&self, origin: &str, room: &str, epoch: &str, key: &[u8; 32]) -> Result<Vec<u8>> {
        ensure!(self.valid(), "Invalid packet");
        let mut wire = hex::decode(&self.body)?;
        let (iv, body) = wire.split_at_mut(12);
        let nonce =
            aead::Nonce::try_assume_unique_for_key(iv).map_err(|_| anyhow!("Invalid nonce"))?;
        let cipher = self.cipher(origin, room, epoch, key, "offer")?;
        Ok(cipher
            .open_in_place(nonce, aead::Aad::empty(), body)
            .map_err(|_| anyhow!("Invalid envelope"))?
            .to_vec())
    }

    pub fn answer(
        &self,
        origin: &str,
        room: &str,
        epoch: &str,
        key: &[u8; 32],
        mut body: Vec<u8>,
    ) -> Result<String> {
        let iv = random::<12>()?;
        let cipher = self.cipher(origin, room, epoch, key, "answer")?;
        cipher
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(iv),
                aead::Aad::empty(),
                &mut body,
            )
            .map_err(|_| anyhow!("Cannot seal response"))?;
        Ok(hex::encode(iv) + &hex::encode(body))
    }
}
