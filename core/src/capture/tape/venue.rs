//! Authenticated records for crash-recoverable venue audio. Each part has a distinct key.
use super::Pass;
use aes_gcm::Aes256Gcm;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use std::io::{self, Write};

const MAGIC: &[u8] = b"ZVEN\x01";
/// Random 96-bit IV per authenticated write, including recovery rewrites.
const IV_BYTES: usize = 12;
/// Bound a five-minute part even at Opus' maximum packet size.
pub(crate) const LIMIT_BYTES: u64 = 32 * 1024 * 1024;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "venue.audio")
}

pub(crate) struct Writer<W> {
    inner: W,
    cipher: Aes256Gcm,
    position: u64,
}

impl<W: Write> Writer<W> {
    pub(crate) fn new(mut inner: W, key: &[u8; 32]) -> io::Result<Self> {
        inner.write_all(MAGIC)?;
        Ok(Self { inner, cipher: Aes256Gcm::new(key.into()), position: 0 })
    }

    pub(crate) fn finish(mut self) -> io::Result<W> {
        self.inner.flush()?;
        Ok(self.inner)
    }
}

impl<W: Write> Write for Writer<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut iv = [0; IV_BYTES];
        getrandom::fill(&mut iv).map_err(|_| invalid())?;
        let payload = Payload { msg: buf, aad: &self.position.to_le_bytes() };
        let sealed = self.cipher.encrypt(&iv.into(), payload).map_err(|_| invalid())?;
        let len = u32::try_from(sealed.len()).map_err(|_| invalid())?;
        self.inner.write_all(&len.to_le_bytes())?;
        self.inner.write_all(&iv)?;
        self.inner.write_all(&sealed)?;
        self.position += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub(crate) fn open(
    bytes: &[u8],
    key: &[u8; 32],
    partial: bool,
    pass: &Pass,
) -> io::Result<Vec<u8>> {
    if !matches!(pass, Pass::City) {
        return Err(invalid());
    }
    let mut rest = bytes.strip_prefix(MAGIC).ok_or_else(invalid)?;
    let cipher = Aes256Gcm::new(key.into());
    let mut out = Vec::new();
    while !rest.is_empty() {
        if partial && !out.is_empty() && rest.starts_with(&[0; 4]) && rest.iter().all(|&b| b == 0) {
            break;
        }
        let record = rest.split_first_chunk::<4>().and_then(|(size, tail)| {
            let (iv, tail) = tail.split_first_chunk::<IV_BYTES>()?;
            let (msg, next) = tail.split_at_checked(u32::from_le_bytes(*size) as usize)?;
            Some((iv, msg, next))
        });
        let Some((iv, msg, next)) = record else {
            if partial && !out.is_empty() {
                break;
            }
            return Err(invalid());
        };
        let payload = Payload { msg, aad: &(out.len() as u64).to_le_bytes() };
        out.extend(cipher.decrypt(iv.into(), payload).map_err(|_| invalid())?);
        rest = next;
    }
    Ok(out)
}
