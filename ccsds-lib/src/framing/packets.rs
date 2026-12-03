use std::{
    collections::{HashMap, VecDeque},
    fmt::Display,
};

use tracing::{debug, trace};

use crate::framing::{Frame, Vcid, MPDU};
use crate::spacepacket::{Packet, PrimaryHeader};

/// Per-channel framing configuration
#[derive(Clone, Debug, Default)]
struct ChannelConfig {
    izone_len: usize,
    // Frame header error correction
    fhec: bool,
    // Frame error correction
    fec: bool,
    // Operational control field
    ocf: bool,
}

/// Demux packets from frames.
///
/// Packets are decoded in the order in which they are received, per VCID. The demux process
/// handles cases where packets are contiguous, i.e., the next packet header follows immediately
/// after the current, and also where there is a single packet per frame (FHP is always 0 and
/// the frame is 0 padded to make length).
///
/// Packet data may be dropped/lost in the following cases:
///
/// * Not enough data left to construct an entire frame.
/// * Not enough data left to construct an entire packet.
/// * Not enough data within the frame to construct a packet primary header.
/// * Frame received with that contains errors ([Integrity::Uncorrectable](crate::framing),
///   [Integrity::NotCorrected](crate::framing))
/// * Invalid MPDU first header pointer value
/// * The previous packet is incomplete where the next frame's first header pointer says it ends.
///   Any bytes between the end of a complete packet and the first header pointer are padding and
///   are discarded.
/// * Discontinuity in the frame counter from the current frame to the previous frame of the same
///   VCID.
///
/// # Example
/// ```
/// use ccsds::framing::{Frame, PacketDemux};
/// use ccsds::spacepacket::Packet;
///
/// let frames = vec![Frame::decode(&vec![0u8; 1020])];
/// let packets: Vec<Packet> = PacketDemux::new(frames.into_iter()).with_defaults(0, false, false, false).collect();
/// ```
#[derive(Clone, Debug)]
pub struct PacketDemux<I>
where
    I: Iterator<Item = Frame> + Send,
{
    frames: I,

    // Cache of partial packet data from frames that has not yet been decoded into
    // packets. There should only be up to about 1 frame worth of data in the cache
    cache: HashMap<Vcid, VcidTracker>,
    // Packets that have already been decoded and are waiting to be provided.
    ready: VecDeque<Packet>,
    default_config: Option<ChannelConfig>,
    channel_config: HashMap<Vcid, ChannelConfig>,
}

impl<I> PacketDemux<I>
where
    I: Iterator<Item = Frame> + Send,
{
    /// Create a new [PacketDemux].
    ///
    /// # Arguments:
    /// * `frames` - Frames to demux packets from
    pub fn new(frames: I) -> Self {
        Self {
            frames,
            cache: HashMap::default(),
            ready: VecDeque::default(),
            channel_config: HashMap::default(),
            default_config: None,
        }
    }

    /// Set the default framing configuration if no per-channel configuration is avaialble.
    ///
    /// # Arguments
    /// * `izone_len` - Insert zone length in bytes.
    /// * `fhec` - Frame header contains frame header error control bytes
    /// * `ocf` - Frame trailer contains operational control field bytes
    /// * `fec` - Frame trailer contains frame error control bytes
    pub fn with_defaults(mut self, izone_len: usize, fhec: bool, ocf: bool, fec: bool) -> Self {
        self.default_config = Some(ChannelConfig {
            izone_len,
            fhec,
            ocf,
            fec,
        });
        self
    }

    /// Add an chanel specific framing configuration.
    pub fn with_channel_config(
        mut self,
        vcid: Vcid,
        izone_len: usize,
        fhec: bool,
        ocf: bool,
        fec: bool,
    ) -> PacketDemux<I> {
        self.channel_config.insert(
            vcid,
            ChannelConfig {
                izone_len,
                fhec,
                ocf,
                fec,
            },
        );
        self
    }

    /// Get a frames MPDU based on the channel config
    fn mpdu(&self, frame: &Frame) -> Option<MPDU> {
        let cfg = self
            .channel_config
            .get(&frame.header.vcid)
            .or(self.default_config.as_ref())?;
        frame.mpdu(cfg.izone_len, cfg.ocf, cfg.fec, cfg.fhec)
    }
}

impl<I> Iterator for PacketDemux<I>
where
    I: Iterator<Item = Frame> + Send,
{
    type Item = Packet;

    fn next(&mut self) -> Option<Self::Item> {
        // If there are packets ready to go, provide the oldest one
        if let Some(packet) = self.ready.pop_front() {
            return Some(packet);
        }

        // No packet ready, we have to find one
        'next_frame: loop {
            let frame = self.frames.next();
            let Some(frame) = frame else {
                break;
            };

            let frame_counter = frame.state.clone().unwrap_or_default();
            // The data in a duplicate frame was already seen, using it again would corrupt the
            // packet data being tracked.
            if frame_counter.duplicate {
                trace!(
                    vcid = frame.header.vcid,
                    counter = frame.header.counter,
                    "duplicate frame, dropping"
                );
                continue 'next_frame;
            }

            let mpdu = match self.mpdu(&frame) {
                Some(m) => m,
                None => {
                    debug!("demux failed to extract mpdu from frame");
                    return None;
                }
            };
            let tracker = self
                .cache
                .entry(frame.header.vcid)
                .or_insert(VcidTracker::new(frame.header.vcid));

            // Frame error indicates there are frames missing _before_ this one -- this one is
            // still useable, so clear the existing cache and continue to process this frame.
            if frame_counter.missing > 0 {
                trace!(vcid = frame.header.vcid, tracker=%tracker, missing=frame_counter.missing, "missing frames, dropping tracker");
                tracker.reset();
            }

            if tracker.sync {
                if mpdu.has_header() && !mpdu.is_fill() {
                    // The first header pointer marks where the previous packet ends. Use it
                    // instead of assuming packets run back to back, because some spacecraft pad
                    // the end of each frame with zeros.
                    let payload = mpdu.payload();
                    let offset = mpdu.header_offset();
                    if offset > payload.len() {
                        debug!(
                            "invalid MPDU header offset; value={} buf size={}",
                            offset,
                            payload.len()
                        );
                        tracker.reset();
                        continue 'next_frame;
                    }
                    let (head, rest) = payload.split_at(offset);
                    tracker.cache.extend_from_slice(head);

                    // Whatever the cache holds now is the previous packet, plus any padding.
                    if !is_padding(&tracker.cache) {
                        let need = PrimaryHeader::decode(&tracker.cache)
                            .ok()
                            .map(|h| h.len_minus1 as usize + 1 + PrimaryHeader::LEN);
                        match need {
                            Some(need) if tracker.cache.len() >= need => {
                                let data = tracker.cache[..need].to_vec();
                                self.ready.push_back(Packet {
                                    header: PrimaryHeader::decode(&data)
                                        .expect("failed to decode primary header"),
                                    data,
                                    vcid: Some(tracker.vcid),
                                    offset: 0,
                                });
                            }
                            _ => {
                                debug!(
                                    vcid = frame.header.vcid,
                                    tracker = %tracker,
                                    "partial packet ends before next header, dropping"
                                );
                            }
                        }
                    }
                    tracker.cache = rest.to_vec();
                } else {
                    // No new packet starts in this frame, so all of it continues the current one
                    tracker.cache.extend_from_slice(mpdu.payload());
                }
            } else {
                // No sync, check for the presence of a FPH (first packet header).

                // No way to get sync if we don't have a packet header
                if !mpdu.has_header() {
                    trace!(vcid = %frame.header.vcid, tracker = %tracker, "frame w/o mpdu, dropping");
                    continue;
                }
                // I don't think there should ever be a fill MPDU in a non-fill VCDU, but we check
                // anyways.
                if mpdu.is_fill() {
                    trace!(vcid = %frame.header.vcid, tracker = %tracker, "fill mpdu, dropping");
                    continue;
                }

                if mpdu.header_offset() > mpdu.payload().len() {
                    debug!(
                        "invalid MPDU header offset; value={} buf size={}",
                        mpdu.header_offset(),
                        mpdu.payload().len()
                    );
                    continue;
                }

                // We have valid packet header, so we have sync; init the cache
                tracker.sync = true;
                tracker.cache = mpdu.payload()[mpdu.header_offset()..].to_vec();
            }

            // Nothing but zero padding is left, so there is no packet to wait for.
            if is_padding(&tracker.cache) {
                tracker.cache.clear();
                continue 'next_frame;
            }

            // Handle the case where there are not enough bytes to read a complete header and
            // just collect the next frame. I'm not sure if this should really happen, but we
            // cover the case anyways.
            if tracker.cache.len() < PrimaryHeader::LEN {
                continue 'next_frame;
            }

            // The start of the cache should always contain a packet primary header
            let mut header =
                PrimaryHeader::decode(&tracker.cache).expect("failed to decode primary header");

            // Make sure we have enough data to fully construct the packet indicated by the header
            let mut need = header.len_minus1 as usize + 1 + PrimaryHeader::LEN;
            if tracker.cache.len() < need {
                continue 'next_frame;
            }

            // The tracker cache has enough data to construct at least the first packet available
            // in the tracker cache. It's possible the cache also has enough data for additional
            // packets as well, so continue constructing packets from the cache while there is more
            // cache data available. Created packets are pushed onto the ready queue.
            loop {
                // data is for the current packet, tail is what's left of the cache
                let (data, tail) = tracker.cache.split_at(need);
                let packet = Packet {
                    header: PrimaryHeader::decode(data).expect("failed to decode primary header"),
                    data: data.to_vec(),
                    vcid: Some(tracker.vcid),
                    offset: 0,
                };
                tracker.cache = tail.to_vec();
                self.ready.push_back(packet);

                if is_padding(&tracker.cache) {
                    tracker.cache.clear();
                    break;
                }
                if tracker.cache.len() < PrimaryHeader::LEN {
                    break;
                }
                header =
                    PrimaryHeader::decode(&tracker.cache).expect("failed to decode primary header");
                need = header.len_minus1 as usize + 1 + PrimaryHeader::LEN;
                if tracker.cache.len() < need {
                    break;
                }
            }

            return self.ready.pop_front();
        }

        // Attempted to read a frame, but the iterator is done.  Make sure to
        // provide a ready frame if there are any.
        self.ready.pop_front()
    }
}

/// True if `buf` is empty or holds only zero bytes.
///
/// Some spacecraft pad the end of a frame with zeros after the last packet. A zero primary header
/// reads as a valid 7 byte packet, so zero-only data is treated as padding and not as packets.
fn is_padding(buf: &[u8]) -> bool {
    buf.iter().all(|b| *b == 0)
}

#[derive(Clone, Debug)]
struct VcidTracker {
    vcid: Vcid,
    /// Caches partial packets for this vcid
    cache: Vec<u8>,
    // True when a FHP has been found and data should be added to cache. False
    // where there is a missing data due to RS failure or missing frames.
    sync: bool,
}

impl VcidTracker {
    fn new(vcid: Vcid) -> Self {
        VcidTracker {
            vcid,
            sync: false,
            cache: vec![],
        }
    }

    fn reset(&mut self) {
        self.cache.clear();
        self.sync = false;
    }
}

impl Display for VcidTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "VcidTracker{{vcid={}, sync={}, cache_len={}}}",
            self.vcid,
            self.sync,
            self.cache.len(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME_LEN: usize = 64;
    const MPDU_START: usize = 6;
    // MPDU data bytes available in a frame
    const AVAIL: usize = FRAME_LEN - MPDU_START - 2;

    /// Build a packet of `total` bytes (primary header included) filled with `fill`.
    fn packet(apid: u16, seq: u16, total: usize, fill: u8) -> Vec<u8> {
        let mut d = vec![fill; total];
        d[0..2].copy_from_slice(&apid.to_be_bytes());
        d[2..4].copy_from_slice(&(0xc000 | seq).to_be_bytes());
        d[4..6].copy_from_slice(&((total - PrimaryHeader::LEN - 1) as u16).to_be_bytes());
        d
    }

    /// Build a frame for VCID 1 with the given first header pointer and MPDU data. The rest of
    /// the frame is zero padded.
    fn frame(counter: u32, fhp: u16, data: &[u8]) -> Frame {
        let mut buf = vec![0u8; FRAME_LEN];
        buf[0] = 0x56;
        buf[1] = 0x01;
        buf[2..5].copy_from_slice(&counter.to_be_bytes()[1..]);
        buf[MPDU_START..MPDU_START + 2].copy_from_slice(&fhp.to_be_bytes());
        buf[MPDU_START + 2..MPDU_START + 2 + data.len()].copy_from_slice(data);
        Frame::decode(&buf)
    }

    fn demux(frames: Vec<Frame>) -> Vec<Vec<u8>> {
        PacketDemux::new(frames.into_iter())
            .with_defaults(0, false, false, false)
            .map(|p| p.data)
            .collect()
    }

    #[test]
    fn padded_frames_one_packet_per_frame() {
        let pkts: Vec<Vec<u8>> = (0..3).map(|i| packet(100 + i, i, 20, 0xaa)).collect();
        let frames = pkts
            .iter()
            .enumerate()
            .map(|(i, p)| frame(i as u32, 0, p))
            .collect();

        assert_eq!(demux(frames), pkts);
    }

    #[test]
    fn packet_spanning_frames() {
        // packet 1 fills frame 0 and 10 bytes of frame 1, packet 2 follows in frame 1
        let p1 = packet(1, 0, AVAIL + 10, 0x11);
        let p2 = packet(2, 0, 20, 0x22);
        let mut f1_data = p1[AVAIL..].to_vec();
        f1_data.extend_from_slice(&p2);
        let frames = vec![frame(0, 0, &p1[..AVAIL]), frame(1, 10, &f1_data)];

        assert_eq!(demux(frames), vec![p1, p2]);
    }

    #[test]
    fn padding_before_pointer_is_discarded() {
        // frame 1 holds the end of packet 1, then padding, then packet 2 at the pointer
        let p1 = packet(1, 0, AVAIL + 4, 0x11);
        let p2 = packet(2, 0, 20, 0x22);
        let mut f1_data = p1[AVAIL..].to_vec();
        f1_data.extend_from_slice(&[0u8; 6]);
        let pointer = f1_data.len() as u16;
        f1_data.extend_from_slice(&p2);
        let frames = vec![frame(0, 0, &p1[..AVAIL]), frame(1, pointer, &f1_data)];

        assert_eq!(demux(frames), vec![p1, p2]);
    }

    #[test]
    fn truncated_packet_is_dropped_and_resyncs() {
        // packet 1 needs more data than frames 0 and 1 hold before frame 1's pointer
        let p1 = packet(1, 0, AVAIL + 30, 0x11);
        let p2 = packet(2, 0, 20, 0x22);
        let mut f1_data = p1[AVAIL..AVAIL + 5].to_vec();
        let pointer = f1_data.len() as u16;
        f1_data.extend_from_slice(&p2);
        let frames = vec![frame(0, 0, &p1[..AVAIL]), frame(1, pointer, &f1_data)];

        assert_eq!(demux(frames), vec![p2]);
    }
}
