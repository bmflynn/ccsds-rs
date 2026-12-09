//! Space packet decoding
mod merge;
mod summary;
pub mod timecode;

use std::fmt::Display;
use std::io::Read;

use serde::{Deserialize, Serialize};

use crate::{framing::Vcid, Error, Result};
pub use merge::*;
pub use summary::*;

pub type Apid = u16;

/// Packet represents a single CCSDS space packet and its associated data.
///
/// This packet contains the primary header data as well as the user data,
/// which may or may not container a secondary header. See the header's
/// `has_secondary_header` flag.
///
/// # Example
/// Create a packet from the minimum number of bytes.
/// ```
/// use ccsds::spacepacket::{Packet, PrimaryHeader};
///
/// let dat: &[u8] = &[
///     // primary header bytes
///     0xd, 0x59, 0xd2, 0xab, 0x0, 07,
///     // Cds timecode bytes in secondary header (not decoded here)
///     0x52, 0xc0, 0x0, 0x0, 0x0, 0xa7, 0x0, 0xdb, 0xff,
///     // minimum 1 byte of user data
///     0xff
/// ];
/// let packet = Packet::decode(dat)?;
/// assert_eq!(packet.header.apid, 1369);
/// # Ok::<(), ccsds::Error>(())
/// ```
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Packet {
    /// All packets have a primary header
    pub header: PrimaryHeader,
    /// All packet bytes, including header and user data
    #[serde(with = "serde_bytes")]
    pub data: Vec<u8>,
    /// Virtual channel this packet was received on, if known.
    ///
    /// Set by the frame-to-packet demux. `None` for packets decoded directly from bytes,
    /// because packet bytes do not carry a VCID. The same APID may be used on more than one
    /// VCID, so use `(vcid, apid)` to identify a packet stream when this is set.
    pub vcid: Option<Vcid>,

    pub(crate) offset: usize,
}

impl Display for Packet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Packet{{header: {:?}, data:[len={}]}}",
            self.header,
            self.data.len()
        )?;
        Ok(())
    }
}

impl Packet {
    const MAX_LEN: usize = 65536;

    #[must_use]
    pub fn is_first(&self) -> bool {
        self.header.sequence_flags == PrimaryHeader::SEQ_FIRST
    }

    #[must_use]
    pub fn is_last(&self) -> bool {
        self.header.sequence_flags == PrimaryHeader::SEQ_LAST
    }

    #[must_use]
    pub fn is_cont(&self) -> bool {
        self.header.sequence_flags == PrimaryHeader::SEQ_CONTINUATION
    }

    #[must_use]
    pub fn is_standalone(&self) -> bool {
        self.header.sequence_flags == PrimaryHeader::SEQ_UNSEGMENTED
    }
}

impl Packet {
    /// Read a single [Packet].
    ///
    /// # Errors:
    /// [Error::NotEnoughData] if `buf` does not contain enough data for packet header and the
    /// length described by that header.
    pub fn decode(buf: &[u8]) -> Result<Packet> {
        if buf.len() < PrimaryHeader::LEN {
            return Err(Error::NotEnoughData {
                got: buf.len(),
                wanted: PrimaryHeader::LEN,
            });
        }
        let ph = PrimaryHeader::decode(&buf[..PrimaryHeader::LEN])?;
        let data_len = ph.len_minus1 as usize + 1;
        let total_len = PrimaryHeader::LEN + data_len;
        if buf.len() < total_len {
            return Err(Error::NotEnoughData {
                got: buf.len(),
                wanted: total_len,
            });
        }
        Ok(Packet {
            header: ph,
            data: buf[..total_len].to_vec(),
            vcid: None,
            offset: 0,
        })
    }

    /// Decode a [Packet] by reading bytes from `reader`.
    ///
    /// # Errors
    /// Any IO errors that occur reading from `reader` are forwarded.
    pub fn read<R>(reader: &mut R) -> Result<Packet>
    where
        R: Read + Send,
    {
        let mut buf = vec![0u8; Packet::MAX_LEN];
        reader.read_exact(&mut buf[..PrimaryHeader::LEN])?;

        let ph = PrimaryHeader::decode(&buf[..PrimaryHeader::LEN])?;

        let data_len = ph.len_minus1 as usize + 1;
        let total_len = PrimaryHeader::LEN + data_len;
        assert!(
            total_len <= buf.len(),
            "total packet len from header should never be larger than max packet len"
        );
        reader.read_exact(&mut buf[PrimaryHeader::LEN..total_len])?;

        Ok(Packet {
            header: ph,
            data: buf[..total_len].to_vec(),
            vcid: None,
            offset: 0,
        })
    }
}

/// CCSDS Primary Header
///
/// The primary header format is common to all CCSDS space packets.
///
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct PrimaryHeader {
    pub version: u8,
    pub type_flag: u8,
    pub has_secondary_header: bool,
    pub apid: Apid,
    /// Defines a packets grouping. See the `SEQ_*` values.
    pub sequence_flags: u8,
    pub sequence_id: u16,
    pub len_minus1: u16,
}

impl PrimaryHeader {
    /// Size of a ``PrimaryHeader``
    pub const LEN: usize = 6;
    /// Maximum supported sequence id value
    pub const SEQ_MAX: u16 = 16383;
    /// Packet is the first packet in a packet group
    pub const SEQ_FIRST: u8 = 1;
    /// Packet is a part of a packet group, but not first and not last
    pub const SEQ_CONTINUATION: u8 = 0;
    /// Packet is the last packet in a packet group
    pub const SEQ_LAST: u8 = 2;
    /// Packet is not part of a packet group, i.e., standalone.
    pub const SEQ_UNSEGMENTED: u8 = 3;

    /// Decode from bytes. Returns `None` if there are not enough bytes to construct the
    /// header.
    pub fn decode(buf: &[u8]) -> Result<Self> {
        if buf.len() < Self::LEN {
            return Err(Error::NotEnoughData {
                got: buf.len(),
                wanted: Self::LEN,
            });
        }
        let d1 = u16::from_be_bytes([buf[0], buf[1]]);
        let d2 = u16::from_be_bytes([buf[2], buf[3]]);
        let d3 = u16::from_be_bytes([buf[4], buf[5]]);

        Ok(PrimaryHeader {
            version: ((d1 >> 13) & 0x7) as u8,
            type_flag: ((d1 >> 12) & 0x1) as u8,
            has_secondary_header: ((d1 >> 11) & 0x1) == 1,
            apid: (d1 & 0x7ff),
            sequence_flags: ((d2 >> 14) & 0x3) as u8,
            sequence_id: (d2 & 0x3fff),
            len_minus1: d3,
        })
    }
}

/// Packet data representing a CCSDS packet group according to the packet
/// sequencing value in primary header.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PacketGroup {
    /// Virtual channel of the packets in this group, if known. See [Packet::vcid].
    pub vcid: Option<Vcid>,
    pub apid: Apid,
    pub packets: Vec<Packet>,
}

impl PacketGroup {
    /// Return true if this packet group is complete.
    ///
    /// Valid means at least 1 packet and all the packets for a complete group with no missing
    /// packets.
    #[must_use]
    pub fn complete(&self) -> bool {
        if self.packets.is_empty() {
            false
        } else if self.packets.len() == 1 {
            self.packets[0].is_standalone()
        } else {
            self.packets[0].is_first()
                && self.packets.last().unwrap().is_last()
                && !self.have_missing()
        }
    }

    /// Return true when one or more packets are missing before this packet.
    #[must_use]
    pub fn have_missing(&self) -> bool {
        for (a, b) in self.packets.iter().zip(self.packets[1..].iter()) {
            if missing_packets(b.header.sequence_id, a.header.sequence_id) > 0 {
                return true;
            }
        }
        false
    }
}

/// Calculate the number of missing sequence ids.
///
/// `cur` is the current sequence id. `last` is the sequence id seen before `cur`. Sequence ids
/// are 14 bits and wrap, so the result is `(cur - last - 1)` modulo 16384.
///
/// If `cur == last` the result is 0. A repeated sequence id is almost always a duplicate packet,
/// not a loss of exactly 16383 packets, so it is not reported as missing. This means a loss of
/// exactly 16383 packets cannot be detected.
///
/// Inputs are reduced modulo 16384, so values above [PrimaryHeader::SEQ_MAX] do not overflow.
#[must_use]
pub fn missing_packets(cur: u16, last: u16) -> u16 {
    let modulus = u32::from(PrimaryHeader::SEQ_MAX) + 1;
    let cur = u32::from(cur) % modulus;
    let last = u32::from(last) % modulus;
    if cur == last {
        return 0;
    }
    // cannot truncate, the result is always less than modulus
    ((cur + modulus - last - 1) % modulus) as u16
}

struct PacketDecoder<R: Read + Send> {
    pub reader: R,
    pub offset: usize,
}

impl<R: Read + Send> PacketDecoder<R> {
    pub fn new(reader: R) -> Self {
        PacketDecoder { reader, offset: 0 }
    }
}

impl<R> Iterator for PacketDecoder<R>
where
    R: Read + Send,
{
    type Item = Result<Packet>;

    fn next(&mut self) -> Option<Self::Item> {
        match Packet::read(&mut self.reader) {
            Ok(mut p) => {
                p.offset = self.offset;
                self.offset += PrimaryHeader::LEN + p.header.len_minus1 as usize + 1;
                Some(Ok(p))
            }
            Err(err) => {
                if let Error::Io(ref ioerr) = err {
                    if ioerr.kind() == std::io::ErrorKind::UnexpectedEof {
                        return None;
                    }
                }
                Some(Err(err))
            }
        }
    }
}

/// Return an iterator providing [Packet] data read from a byte synchronized ungrouped
/// packet stream.
///
/// For packet streams that may contain packets that utilize packet grouping see
/// ``decode_packet_groups``.
///
/// # Examples
/// ```
/// use ccsds::spacepacket::decode_packets;
///
/// let dat: &[u8] = &[
///     // primary header bytes
///     0xd, 0x59, 0xd2, 0xab, 0x0, 07,
///     // CDS timecode bytes in secondary header
///     0x52, 0xc0, 0x0, 0x0, 0x0, 0xa7, 0x0, 0xdb, 0xff,
///     // minimum 1 byte of user data
///     0xff
/// ];
///
/// let r = std::io::BufReader::new(dat);
/// for packet in decode_packets(r).filter_map(Result::ok) {
///     assert_eq!(packet.header.apid, 1369);
/// }
/// ```
///
/// # Errors
/// Any IO errors reading from `reader` are forwarded, except
/// [Error::UnexpectedEof](enum@std::io::ErrorKind) that terminates the iterator.
pub fn decode_packets<R>(reader: R) -> impl Iterator<Item = Result<Packet>> + Send
where
    R: Read + Send,
{
    PacketDecoder::new(reader)
}

/// Return an [Iterator] that groups read packets into [PacketGroup]s.
///
/// This is necessary for packet streams containing APIDs that utilize packet grouping sequence
/// flags values [SEQ_FIRST](PrimaryHeader), [SEQ_CONTINUATION](PrimaryHeader), and
/// [SEQ_LAST](PrimaryHeader). It can also be used for
/// non-grouped APIDs ([SEQ_UNSEGMENTED](PrimaryHeader)), however, it is not necessary in such
/// cases and will result in each group containing a single packet.
/// See [sequence_flags](PrimaryHeader).
///
/// # Examples
///
/// Reading packets from data file of space packets (level-0) would look something
/// like this:
/// ```
/// use ccsds::spacepacket::{Packet, collect_groups};
///
/// // data file stand-in
/// let dat: &[u8] = &[
///     // primary header bytes
///     0xd, 0x59, 0xd2, 0xab, 0x0, 07,
///     // CDS timecode bytes in secondary header
///     0x52, 0xc0, 0x0, 0x0, 0x0, 0xa7, 0x0, 0xdb, 0xff,
///     // minimum 1 byte of user data
///     0xff
/// ];
///
/// let packets = vec![Packet::decode(dat)?];
/// for group in collect_groups(packets.into_iter()).filter_map(Result::ok) {
///     assert_eq!(group.apid, 1369);
/// }
/// # Ok::<(), ccsds::Error>(())
/// ```
pub fn collect_groups<I>(packets: I) -> impl Iterator<Item = Result<PacketGroup>> + Send
where
    I: Iterator<Item = Packet> + Send,
{
    PacketGroupIter::with_packets(packets)
}

struct PacketGroupIter<I>
where
    I: Iterator<Item = Packet> + Send,
{
    packets: I,
    cached: Option<Packet>,
    done: bool,
}

impl<I> PacketGroupIter<I>
where
    I: Iterator<Item = Packet> + Send,
{
    /// Create an iterator that sources packets directly from the provided vanilla
    /// iterator.
    ///
    /// Results genreated by the iterator will always be `Ok`.
    fn with_packets(packets: I) -> Self {
        PacketGroupIter {
            packets,
            cached: None,
            done: false,
        }
    }
}

impl<I> Iterator for PacketGroupIter<I>
where
    I: Iterator<Item = Packet> + Send,
{
    type Item = Result<PacketGroup>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            // only happens when we finish with a packet left in the cache
            return None;
        }

        let mut group: Option<PacketGroup> = None;
        loop {
            // Get packet from cache first, then try iter
            let packet = match self.cached.take() {
                Some(packet) => packet,
                None => match self.packets.next() {
                    Some(packet) => packet,
                    None => {
                        // nothing cached and iter is done
                        break;
                    }
                },
            };

            group = match group.take() {
                None => {
                    // standalone packet with no current group, just return it
                    if packet.is_standalone() {
                        return Some(Ok(PacketGroup {
                            vcid: packet.vcid,
                            apid: packet.header.apid,
                            packets: vec![packet],
                        }));
                    }
                    // A last packet with no group to end is an incomplete group, return it now
                    // rather than letting it swallow the packets that follow.
                    if packet.is_last() {
                        return Some(Ok(PacketGroup {
                            vcid: packet.vcid,
                            apid: packet.header.apid,
                            packets: vec![packet],
                        }));
                    }
                    // start a new group with our packet
                    Some(PacketGroup {
                        vcid: packet.vcid,
                        apid: packet.header.apid,
                        packets: vec![packet],
                    })
                }
                Some(mut group) => {
                    // A different (vcid, apid) indicates we're done with this group. A first or
                    // standalone packet of the same apid also ends the current group, which is
                    // incomplete because it never saw its last packet. In both cases we have a
                    // packet, so we must cache it for use on next iter.
                    if packet.header.apid != group.packets[0].header.apid
                        || packet.vcid != group.vcid
                        || packet.is_first()
                        || packet.is_standalone()
                    {
                        self.cached = Some(packet);
                        return Some(Ok(group));
                    }
                    // Adding to group we already started. A last packet completes it.
                    let is_last = packet.is_last();
                    group.packets.push(packet);
                    if is_last {
                        return Some(Ok(group));
                    }
                    Some(group)
                }
            };
        }

        // If we have one, return it.
        if let Some(group) = group {
            return Some(Ok(group));
        }

        // Clear cache
        self.done = true;
        match self.cached.take() {
            Some(packet) => Some(Ok(PacketGroup {
                vcid: packet.vcid,
                apid: packet.header.apid,
                packets: vec![packet],
            })),
            None => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use summary::Summary;

    use super::*;

    #[test]
    fn test_decode_packet() {
        let dat: [u8; 15] = [
            // Primary/secondary header and a single byte of user data
            0xd, 0x59, 0xd2, 0xab, 0x0, 0x8, 0x52, 0xc0, 0x0, 0x0, 0x0, 0xa7, 0x0, 0xdb, 0xff,
        ];
        let packet = Packet::decode(&dat).unwrap();

        assert_eq!(packet.header.version, 0);
    }

    #[test]
    fn test_decode_header() {
        let dat: [u8; 6] = [
            // bytes from a SNPP CrIS packet
            0xd, 0x59, 0xd2, 0xab, 0xa, 0x8f,
        ];
        let ph = PrimaryHeader::decode(&dat).unwrap();

        assert_eq!(ph.version, 0);
        assert_eq!(ph.type_flag, 0);
        assert!(ph.has_secondary_header);
        assert_eq!(ph.apid, 1369);
        assert_eq!(ph.sequence_flags, 3);
        assert_eq!(ph.sequence_id, 4779);
        assert_eq!(ph.len_minus1, 2703);
    }

    #[test]
    fn packet_iter_test() {
        #[rustfmt::skip]
        let dat: &[u8] = &[
            // Primary/secondary header and a single byte of user data
            // byte 4 is sequence number 1 & 2
            0xd, 0x59, 0xc0, 0x01, 0x0, 0x8, 0x52, 0xc0, 0x0, 0x0, 0x0, 0xa7, 0x0, 0xdb, 0xff,
            0xd, 0x59, 0xc0, 0x02, 0x0, 0x8, 0x52, 0xc0, 0x0, 0x0, 0x0, 0xa7, 0x0, 0xdb, 0xff,
        ];

        // FIXME: Testing the summary should probably be a separate test
        let mut summary = Summary::default();
        let packets: Vec<Packet> = decode_packets(dat)
            .map(|z| z.unwrap())
            .inspect(|p| {
                summary.add(p);
            })
            .collect();

        assert_eq!(packets.len(), 2);
        assert_eq!(packets[0].header.apid, 1369);
        assert_eq!(packets[0].header.sequence_id, 1);
        assert_eq!(&packets[0].data[..], &dat[..15]);
        assert_eq!(packets[1].header.sequence_id, 2);
        assert_eq!(&packets[1].data[..], &dat[15..]);
    }

    #[test]
    fn groups_split_on_vcid_change() {
        #[rustfmt::skip]
        let dat: &[u8] = &[
            // first (flags=1) and last (flags=2) packets of one APID
            0xd, 0x59, 0x40, 0x01, 0x0, 0x8, 0x52, 0xc0, 0x0, 0x0, 0x0, 0xa7, 0x0, 0xdb, 0xff,
            0xd, 0x59, 0x80, 0x02, 0x0, 0x8, 0x52, 0xc0, 0x0, 0x0, 0x0, 0xa7, 0x0, 0xdb, 0xff,
        ];
        let mut a = Packet::decode(&dat[..15]).unwrap();
        let mut b = Packet::decode(&dat[15..]).unwrap();

        a.vcid = Some(1);
        b.vcid = Some(1);
        let groups: Vec<_> = collect_groups(vec![a.clone(), b.clone()].into_iter())
            .map(|g| g.unwrap())
            .collect();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].vcid, Some(1));
        assert_eq!(groups[0].packets.len(), 2);

        b.vcid = Some(2);
        let groups: Vec<_> = collect_groups(vec![a, b].into_iter())
            .map(|g| g.unwrap())
            .collect();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].vcid, Some(1));
        assert_eq!(groups[1].vcid, Some(2));
    }

    /// Make a packet for apid 1369 with sequence `flags` (see `PrimaryHeader::SEQ_*`) and
    /// sequence id `seq`.
    fn seq_packet(flags: u8, seq: u8) -> Packet {
        #[rustfmt::skip]
        let dat: [u8; 15] = [
            0xd, 0x59, (flags << 6), seq, 0x0, 0x8, 0x52, 0xc0, 0x0, 0x0, 0x0, 0xa7, 0x0, 0xdb, 0xff,
        ];
        Packet::decode(&dat).unwrap()
    }

    fn group_flags(groups: &[PacketGroup]) -> Vec<Vec<u8>> {
        groups
            .iter()
            .map(|g| g.packets.iter().map(|p| p.header.sequence_flags).collect())
            .collect()
    }

    #[test]
    fn groups_split_on_sequence_flags() {
        const FIRST: u8 = PrimaryHeader::SEQ_FIRST;
        const CONT: u8 = PrimaryHeader::SEQ_CONTINUATION;
        const LAST: u8 = PrimaryHeader::SEQ_LAST;
        // Two back to back groups of the same apid, i.e., no apid change to end the first
        let packets = vec![
            seq_packet(FIRST, 0),
            seq_packet(CONT, 1),
            seq_packet(CONT, 2),
            seq_packet(LAST, 3),
            seq_packet(FIRST, 4),
            seq_packet(CONT, 5),
            seq_packet(LAST, 6),
        ];
        let groups: Vec<_> = collect_groups(packets.into_iter())
            .map(|g| g.unwrap())
            .collect();

        assert_eq!(
            group_flags(&groups),
            vec![vec![FIRST, CONT, CONT, LAST], vec![FIRST, CONT, LAST]]
        );
        assert!(groups.iter().all(PacketGroup::complete));
    }

    #[test]
    fn group_missing_last_is_incomplete() {
        const FIRST: u8 = PrimaryHeader::SEQ_FIRST;
        const CONT: u8 = PrimaryHeader::SEQ_CONTINUATION;
        const LAST: u8 = PrimaryHeader::SEQ_LAST;
        // The last packet of the first group was lost
        let packets = vec![
            seq_packet(FIRST, 0),
            seq_packet(CONT, 1),
            seq_packet(FIRST, 3),
            seq_packet(LAST, 4),
        ];
        let groups: Vec<_> = collect_groups(packets.into_iter())
            .map(|g| g.unwrap())
            .collect();

        assert_eq!(
            group_flags(&groups),
            vec![vec![FIRST, CONT], vec![FIRST, LAST]]
        );
        assert!(!groups[0].complete());
        assert!(groups[1].complete());
    }

    #[test]
    fn stray_last_and_standalone_are_their_own_groups() {
        const FIRST: u8 = PrimaryHeader::SEQ_FIRST;
        const LAST: u8 = PrimaryHeader::SEQ_LAST;
        const STANDALONE: u8 = PrimaryHeader::SEQ_UNSEGMENTED;
        // A last with no group, a standalone after an open group, then a normal group
        let packets = vec![
            seq_packet(LAST, 0),
            seq_packet(FIRST, 1),
            seq_packet(STANDALONE, 2),
            seq_packet(FIRST, 3),
            seq_packet(LAST, 4),
        ];
        let groups: Vec<_> = collect_groups(packets.into_iter())
            .map(|g| g.unwrap())
            .collect();

        assert_eq!(
            group_flags(&groups),
            vec![vec![LAST], vec![FIRST], vec![STANDALONE], vec![FIRST, LAST]]
        );
    }

    #[test]
    fn test_missing_packets() {
        assert_eq!(missing_packets(5, 4), 0);
        assert_eq!(missing_packets(5, 3), 1);
        assert_eq!(missing_packets(0, PrimaryHeader::SEQ_MAX), 0);
        assert_eq!(missing_packets(0, PrimaryHeader::SEQ_MAX - 1), 1);
        // A repeated sequence id is a duplicate, not a full wrap
        assert_eq!(missing_packets(0, 0), 0);
        assert_eq!(missing_packets(100, 100), 0);
        assert_eq!(
            missing_packets(PrimaryHeader::SEQ_MAX, PrimaryHeader::SEQ_MAX),
            0
        );
        // Gaps across the wrap
        assert_eq!(missing_packets(3, PrimaryHeader::SEQ_MAX - 1), 4);
        assert_eq!(
            missing_packets(PrimaryHeader::SEQ_MAX, 0),
            PrimaryHeader::SEQ_MAX - 1
        );
        // Largest detectable loss, everything but the repeated id
        assert_eq!(missing_packets(99, 100), PrimaryHeader::SEQ_MAX - 1);
        // Out of range input does not overflow
        assert_eq!(missing_packets(1, u16::MAX), 1);
    }
}
