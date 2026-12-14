//! FNS codec-private little-endian field helpers, kept local per codec like FMID and FWRP.

use flutz_core::{FlutzError, Result};

use super::model::OptionalU64;

fn invalid(message: impl Into<String>) -> FlutzError {
    FlutzError::InvalidInput(message.into())
}

pub(super) fn write_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

pub(super) fn write_f64(out: &mut Vec<u8>, value: f64) {
    write_u64(out, value.to_bits());
}

pub(super) fn write_bool(out: &mut Vec<u8>, value: bool) {
    out.push(u8::from(value));
}

pub(super) fn write_exact_4(out: &mut Vec<u8>, value: [u8; 4]) {
    out.extend_from_slice(&value);
}

pub(super) fn write_utf8_into(out: &mut Vec<u8>, text: &str) {
    write_blob_into(out, text.as_bytes());
}

pub(super) fn write_blob_into(out: &mut Vec<u8>, bytes: &[u8]) {
    write_u64(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

pub(super) struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.offset
    }

    fn read(&mut self, len: usize) -> Result<&'a [u8]> {
        if len > self.remaining() {
            return Err(invalid("FNS payload is truncated"));
        }
        let slice = &self.bytes[self.offset..self.offset + len];
        self.offset += len;
        Ok(slice)
    }

    pub(super) fn read_exact_4(&mut self) -> Result<[u8; 4]> {
        let bytes = self.read(4)?;
        Ok([bytes[0], bytes[1], bytes[2], bytes[3]])
    }

    pub(super) fn read_u64(&mut self) -> Result<u64> {
        let bytes = self.read(8)?;
        let mut value = [0u8; 8];
        value.copy_from_slice(bytes);
        Ok(u64::from_le_bytes(value))
    }

    pub(super) fn read_f64(&mut self) -> Result<f64> {
        Ok(f64::from_bits(self.read_u64()?))
    }

    pub(super) fn read_bool(&mut self) -> Result<bool> {
        match self.read(1)?[0] {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(invalid("boolean field must be 0 or 1")),
        }
    }

    pub(super) fn read_optional_u64(&mut self) -> Result<OptionalU64> {
        Ok(OptionalU64 {
            set: self.read_bool()?,
            value: self.read_u64()?,
        })
    }

    pub(super) fn read_usize(&mut self, field: &str) -> Result<usize> {
        let value = self.read_u64()?;
        usize::try_from(value).map_err(|_| invalid(format!("{field} {value} does not fit memory")))
    }

    fn read_length(&mut self, field: &str) -> Result<usize> {
        let len = self.read_usize(field)?;
        if len > self.remaining() {
            return Err(invalid(format!(
                "{field} length {len} cannot fit in remaining payload"
            )));
        }
        Ok(len)
    }

    pub(super) fn read_blob(&mut self) -> Result<Vec<u8>> {
        let len = self.read_length("blob")?;
        Ok(self.read(len)?.to_vec())
    }

    pub(super) fn read_utf8(&mut self) -> Result<String> {
        let len = self.read_length("string")?;
        String::from_utf8(self.read(len)?.to_vec())
            .map_err(|error| invalid(format!("invalid UTF-8 string: {error}")))
    }

    pub(super) fn read_length_prefixed_record(&mut self, field: &str) -> Result<&'a [u8]> {
        let len = self.read_length(field)?;
        self.read(len)
    }

    /// Rejects counts whose minimum encoded size cannot fit, before allocating.
    pub(super) fn ensure_count(
        &self,
        count: usize,
        min_item_size: usize,
        field: &str,
    ) -> Result<()> {
        if count
            .checked_mul(min_item_size)
            .is_none_or(|needed| needed > self.remaining())
        {
            return Err(invalid(format!(
                "{field} {count} cannot fit in remaining payload"
            )));
        }
        Ok(())
    }

    pub(super) fn read_remaining(&mut self) -> &'a [u8] {
        let slice = &self.bytes[self.offset..];
        self.offset = self.bytes.len();
        slice
    }

    pub(super) fn finish(&self, chunk_name: &str) -> Result<()> {
        if self.remaining() != 0 {
            return Err(invalid(format!(
                "{chunk_name} contains unexpected trailing bytes"
            )));
        }
        Ok(())
    }
}
