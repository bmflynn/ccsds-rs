use std::ops::Add;

use hifitime::Duration;
use hifitime::Epoch;

use super::Error;
use super::Result;
use super::TimecodeDecoder;

/// Largest number of basic or fine bytes that fit in a u64.
const MAX_BYTES: usize = 8;

/// PField decodes timecodes where the PField is implied, or not present in the timecode
/// bytes.
#[derive(Debug)]
struct PField {
    /// Number of bytes of basic time
    num_basic: usize,
    /// Number of bytes of fine time
    num_fine: usize,
    /// Total length of the pfield
    len: usize,
}

impl PField {
    pub fn decode(buf: &[u8]) -> Result<PField> {
        let first = *buf.first().ok_or(Error::NotEnoughData)?;
        let mut pf = PField {
            num_basic: usize::from((first >> 2) & 0b11) + 1,
            num_fine: usize::from(first & 0b11),
            len: 1,
        };
        // Bit 7 of each p-field octet is the extension flag. Extension octets are:
        // ext(1) | additional basic(2) | additional fine(3) | reserved(2)
        let mut ext = first >> 7 == 1;
        while ext {
            let b = *buf.get(pf.len).ok_or_else(|| {
                Error::InvalidPField("pfield missing required extention bytes".to_string())
            })?;
            pf.num_basic += usize::from((b >> 5) & 0b11);
            pf.num_fine += usize::from((b >> 2) & 0b111);
            pf.len += 1;
            ext = b >> 7 == 1;
        }
        if pf.num_basic > MAX_BYTES || pf.num_fine > MAX_BYTES {
            return Err(Error::InvalidPField(format!(
                "unsupported time size: {} basic, {} fine bytes",
                pf.num_basic, pf.num_fine
            )));
        }

        Ok(pf)
    }

    fn len(&self) -> usize {
        self.len
    }

    fn time_len(&self) -> usize {
        self.num_basic + self.num_fine
    }
}

/// CCSDS CUC [crate::timecode::TimecodeDecoder] where p-field is always present in the data
/// stream (i.e., self-identifying). The only basic time unit currently supported is
/// second.
///
/// P-field extension bytes are supported.
///
/// This decoder will fail if the p-field is **NOT** present.
pub struct PFieldDecoder {
    epoch: Epoch,
    /// Number of nanos per fine time tick
    fine_nanos: u32,
    offset: usize,
}

impl PFieldDecoder {
    /// Use the provided epoch (TAI).
    pub fn new(
        year: i32,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
        nanos: u32,
    ) -> Self {
        PFieldDecoder {
            epoch: hifitime::Epoch::from_gregorian_tai(
                year, month, day, hour, minute, second, nanos,
            ),
            fine_nanos: 0,
            offset: 0,
        }
    }

    pub fn with_offset(mut self, o: usize) -> Self {
        self.offset = o;
        self
    }

    /// Use the provided epoch (TAI).
    pub fn with_epoch(mut self, secs: f64) -> Self {
        self.epoch = hifitime::Epoch::from_tai_seconds(secs);
        self
    }

    pub fn with_fine_nanos(mut self, nanos: u32) -> Self {
        self.fine_nanos = nanos;
        self
    }
}

impl Default for PFieldDecoder {
    fn default() -> Self {
        Self {
            epoch: Epoch::from_gregorian_tai(1958, 1, 1, 0, 0, 0, 0),
            fine_nanos: 0,
            offset: 0,
        }
    }
}

impl TimecodeDecoder for PFieldDecoder {
    fn decode_unix_millis(&self, buf: &[u8]) -> Result<f64> {
        if buf.len() < self.offset {
            return Err(Error::NotEnoughData);
        }
        let buf = &buf[self.offset..];
        let pfield = PField::decode(buf)?;
        if buf.len() < pfield.len() + pfield.time_len() {
            return Err(Error::NotEnoughData);
        }
        decode_cuc(
            &buf[pfield.len()..],
            &self.epoch,
            pfield.num_basic,
            pfield.num_fine,
            self.fine_nanos,
        )
    }
}

/// CCSDS CUC [crate::timecode::TimecodeDecoder] where p-field is not present in the data
/// stream (i.e., p-field configuration is static). The only basic time unit
/// currently supported is second.
///
/// The p-field must not be present in the data stream.
pub struct Decoder {
    epoch: hifitime::Epoch,
    num_basic: usize,
    num_fine: usize,
    fine_nanos: u32,
    len: usize,
    offset: usize,
}

impl Decoder {
    /// Creates a new `Decoder` using the an epoch of Jan 1, 1958 (TAI) and the given number of basic
    /// time bytes.
    pub fn new(num_basic: usize) -> Self {
        Decoder {
            epoch: hifitime::Epoch::from_gregorian_tai(1958, 1, 1, 0, 0, 0, 0),
            num_basic,
            num_fine: 0,
            fine_nanos: 0,
            len: num_basic,
            offset: 0,
        }
    }

    /// Use the provided timecode byte offset.
    pub fn with_offset(mut self, o: usize) -> Self {
        self.offset = o;
        self
    }

    /// Use the provided epoch (TAI).
    pub fn with_epoch(mut self, secs: f64) -> Self {
        self.epoch = hifitime::Epoch::from_tai_seconds(secs);
        self
    }

    /// Use the provided number of fine time config.
    ///
    /// Arguments:
    /// * `num_fine` - Number of bytes of fine time
    /// * `fine_nanos` - The number of nanosecods for each fine time count. A value of 0
    ///   means the standard binary fraction of a second, `1e9 / 256^num_fine` ns per count.
    pub fn with_fine_time(mut self, num_fine: usize, fine_nanos: u32) -> Self {
        self.num_fine = num_fine;
        self.fine_nanos = fine_nanos;
        self.len = self.num_basic + self.num_fine;
        self
    }
}

impl TimecodeDecoder for Decoder {
    fn decode_unix_millis(&self, buf: &[u8]) -> Result<f64> {
        if buf.len() < self.offset + self.len {
            return Err(Error::NotEnoughData);
        }
        decode_cuc(
            &buf[self.offset..],
            &self.epoch,
            self.num_basic,
            self.num_fine,
            self.fine_nanos,
        )
    }
}

/// Big-endian decode of up to 8 bytes.
fn be_u64(bytes: &[u8]) -> u64 {
    let mut out = [0u8; 8];
    out[8 - bytes.len()..].copy_from_slice(bytes);
    u64::from_be_bytes(out)
}

/// Decode CUC timecode from bytes.
///
/// # Arguments
/// * `buf` - Bytes to decode from
/// * `epoch` - Timecode epoch
/// * `num_basic` - Number of bytes for the basic time value
/// * `num_fine` - Number of bytes for the fine time counter
/// * `fine_nanos` - Number of nanosecods per fine time count. This is essentially a
///   multiplier for the fine time counter.
fn decode_cuc(
    buf: &[u8],
    epoch: &Epoch,
    num_basic: usize,
    num_fine: usize,
    fine_nanos: u32,
) -> Result<f64> {
    if num_basic > MAX_BYTES || num_fine > MAX_BYTES {
        return Err(Error::InvalidPField(format!(
            "unsupported time size: {num_basic} basic, {num_fine} fine bytes"
        )));
    }
    if buf.len() < num_basic + num_fine {
        return Err(Error::NotEnoughData);
    }
    let (x, rest) = buf.split_at(num_basic);
    let coarse = be_u64(x);
    let fine = be_u64(&rest[..num_fine]);

    let fine_nanos = if fine_nanos == 0 {
        // Standard CUC: fine time is a binary fraction of a second.
        ((u128::from(fine) * 1_000_000_000) >> (8 * num_fine)) as u64
    } else {
        (fine as f64 * f64::from(fine_nanos)).trunc() as u64
    };

    let dur = Duration::compose(0, 0, 0, 0, coarse, 0, 0, fine_nanos);
    let epoch = (*epoch).add(dur).to_unix_milliseconds();
    Ok(epoch)
}

#[cfg(test)]
mod test {
    use std::str::FromStr;

    use super::*;

    #[test]
    fn eos_cuc() {
        // NASA EOS Spacecraft (GBAD) data
        let buf = vec![0x7d, 0xb5, 0xbf, 0x2f, 0x80, 0x1f];

        let decoder = Decoder::new(4).with_fine_time(2, 15200);
        let got = decoder.decode_unix_millis(&buf).unwrap();

        let expected = Epoch::from_str("2024-10-31T10:49:19.498544800 TAI")
            .unwrap()
            .to_unix_milliseconds();

        assert_eq!(got, expected);
    }

    #[test]
    fn zero_fine_nanos_is_binary_fraction() {
        // 1 fine byte, 0x80 is exactly half a second
        let buf = [0x7d, 0xb5, 0xbf, 0x2f, 0x80];
        let base = Decoder::new(4).decode_unix_millis(&buf[..4]).unwrap();
        let half = Decoder::new(4)
            .with_fine_time(1, 0)
            .decode_unix_millis(&buf)
            .unwrap();
        assert_eq!(half - base, 500.0);

        // 2 fine bytes: 0x801f / 65536 s, truncated to ns
        let buf = [0x7d, 0xb5, 0xbf, 0x2f, 0x80, 0x1f];
        let got = Decoder::new(4)
            .with_fine_time(2, 0)
            .decode_unix_millis(&buf)
            .unwrap();
        let ns = 32799u64 * 1_000_000_000 / 65536;
        assert!((got - base - ns as f64 / 1e6).abs() < 1e-3);
    }

    #[test]
    fn pfield_decoder_default_is_binary_fraction() {
        // p-field: basic=4, fine=1
        let buf = [0b0001_1101, 0x7d, 0xb5, 0xbf, 0x2f, 0x80];
        let base = PFieldDecoder::default()
            .decode_unix_millis(&[0b0001_1100, 0x7d, 0xb5, 0xbf, 0x2f])
            .unwrap();
        let got = PFieldDecoder::default().decode_unix_millis(&buf).unwrap();
        assert_eq!(got - base, 500.0);
    }

    #[test]
    fn pfield_without_extension() {
        // ext=0, id=001, basic=4 bytes, fine=2 bytes
        let pf = PField::decode(&[0b0001_1110]).unwrap();
        assert_eq!((pf.len, pf.num_basic, pf.num_fine), (1, 4, 2));
    }

    #[test]
    fn pfield_with_extension() {
        // octet 1: ext=1, id=001, basic=1 byte, fine=0
        // octet 2: ext=0, +1 basic, +1 fine, reserved=0
        let pf = PField::decode(&[0b1001_0000, 0b0010_0100]).unwrap();
        assert_eq!((pf.len, pf.num_basic, pf.num_fine), (2, 2, 1));
    }

    #[test]
    fn pfield_extension_chain() {
        // second octet has ext=1 with +3 basic, +7 fine; third adds none
        let pf = PField::decode(&[0b1001_0000, 0b1111_1100, 0b0000_0000]).unwrap();
        assert_eq!((pf.len, pf.num_basic, pf.num_fine), (3, 4, 7));
    }

    #[test]
    fn pfield_missing_extension_is_error() {
        assert!(PField::decode(&[0b1001_0000]).is_err());
        assert!(PField::decode(&[]).is_err());
    }

    #[test]
    fn pfield_oversize_is_error() {
        // 4 + 3 + 3 = 10 basic bytes
        assert!(PField::decode(&[0b1001_1100, 0b1110_0000, 0b0110_0000]).is_err());
    }

    #[test]
    fn short_buffer_is_error_not_panic() {
        let buf = [0x7d, 0xb5, 0xbf, 0x2f, 0x80];
        let dec = Decoder::new(4).with_fine_time(2, 15200);
        assert!(matches!(
            dec.decode_unix_millis(&buf),
            Err(Error::NotEnoughData)
        ));
        let dec = Decoder::new(4).with_offset(2);
        assert!(dec.decode_unix_millis(&buf).is_err());
        assert!(PFieldDecoder::default()
            .with_offset(9)
            .decode_unix_millis(&buf)
            .is_err());
    }

    #[test]
    fn oversize_config_is_error_not_panic() {
        let buf = [0u8; 32];
        assert!(Decoder::new(9).decode_unix_millis(&buf).is_err());
        assert!(Decoder::new(4)
            .with_fine_time(9, 1)
            .decode_unix_millis(&buf)
            .is_err());
    }

    #[test]
    fn offset_is_used() {
        let mut buf = vec![0xff, 0xff];
        buf.extend([0x7d, 0xb5, 0xbf, 0x2f, 0x80, 0x1f]);
        let want = Decoder::new(4)
            .with_fine_time(2, 15200)
            .decode_unix_millis(&buf[2..])
            .unwrap();
        let got = Decoder::new(4)
            .with_fine_time(2, 15200)
            .with_offset(2)
            .decode_unix_millis(&buf)
            .unwrap();
        assert_eq!(got, want);

        // p-field decoder: p-field byte is basic=4, fine=2
        let mut pbuf = vec![0xff, 0xff, 0b0001_1110];
        pbuf.extend([0x7d, 0xb5, 0xbf, 0x2f, 0x80, 0x1f]);
        let got = PFieldDecoder::default()
            .with_offset(2)
            .decode_unix_millis(&pbuf)
            .unwrap();
        let want = PFieldDecoder::default()
            .decode_unix_millis(&pbuf[2..])
            .unwrap();
        assert_eq!(got, want);
    }
}
