use std::{
    collections::HashMap,
    fs::{self, File},
    io::{stdout, Write},
    path::Path,
};

use anyhow::{anyhow, Context, Result};
use clap::ValueEnum;

use ccsds::framing::{decode_cadus, Frame, Integrity, SyncOpts, Vcid};
use ccsds::framing::{Payload, RsOpts};
use serde::{Deserialize, Serialize};
use spacecrafts::Spacecraft;
use tracing::info;

use crate::InputReader;

// size of a single block of RS parity for 223/255
const RS_PARITY_LEN: usize = 32;

/// Counts of Reed-Solomon integrity results.
#[derive(Default, Debug, Clone, Serialize)]
pub struct IntegrityCounts {
    pub corrected: usize,
    pub uncorrectable: usize,
    pub ok: usize,
    pub error: usize,
    pub not_performed: usize,
}

impl IntegrityCounts {
    fn tally(&mut self, integrity: &Integrity) {
        match integrity {
            Integrity::Ok => self.ok += 1,
            Integrity::Corrected => self.corrected += 1,
            Integrity::Uncorrectable | Integrity::NotCorrected => self.uncorrectable += 1,
            Integrity::NotPerformed => self.not_performed += 1,
            Integrity::Failed => self.error += 1,
        }
    }
}

#[derive(Default, Debug, Clone, Serialize)]
pub struct Info {
    pub vcid: Vcid,
    pub total_frames: usize,
    pub total_bytes: usize,
    pub missing_frames: usize,
    pub duplicate_frames: usize,
    #[serde(flatten)]
    pub integrity: IntegrityCounts,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct Summary {
    pub total_cadus: usize,
    pub cadu_bytes: usize,
    pub total_frames: usize,
    pub total_bytes: usize,
    pub missing_frames: usize,
    pub duplicate_frames: usize,

    #[serde(flatten)]
    pub integrity: IntegrityCounts,
    pub with_rs: bool,
    pub vcids: HashMap<Vcid, Info>,
}

impl Summary {
    pub fn collect_cadu(&mut self, payload: &Payload, integrity: Option<&Integrity>) {
        self.cadu_bytes += payload.cadu_len();
        self.total_cadus += 1;
        if let Some(integrity) = integrity {
            self.integrity.tally(integrity);
        }
    }

    /// Collect per-frame and per-VCID counts. Per-VCID integrity counts come from `integrity`.
    pub fn collect_frame(&mut self, frame: &Frame, integrity: Option<&Integrity>) {
        self.total_frames += 1;
        self.total_bytes += frame.data.len();

        let channel = self.vcids.entry(frame.header.vcid).or_default();
        channel.vcid = frame.header.vcid;
        channel.total_frames += 1;
        channel.total_bytes += frame.data.len();
        if let Some(integrity) = integrity {
            channel.integrity.tally(integrity);
        }
        let counter = frame.state.clone().unwrap_or_default();
        channel.missing_frames += counter.missing as usize;
        self.missing_frames += counter.missing as usize;
        channel.duplicate_frames += usize::from(counter.duplicate);
        self.duplicate_frames += usize::from(counter.duplicate);
    }
}

#[derive(Clone, Copy, Debug, ValueEnum, Serialize, Deserialize)]
pub enum FrameType {
    Aos,
}

/// General purpose framing that extracts all contained frames to the provided path.
#[allow(clippy::too_many_arguments)]
pub fn frame_aos<O: AsRef<Path>>(
    input: InputReader,
    length: usize,
    pn: bool,
    reed_solomon: Option<u8>,
    reed_solomon_detect: bool,
    reed_solomon_correct: bool,
    reed_solomon_virtualfill: usize,
    reed_solomon_threads: Option<usize>,
    reed_solomon_buffersize: usize,
    include: Vec<Vcid>,
    exclude: Vec<Vcid>,
    output: Option<O>,
) -> Result<Summary> {
    let interleave = reed_solomon.unwrap_or_default();
    let sync_block_len = length + RS_PARITY_LEN * interleave as usize;
    info!("using frame/cadu length: {}/{}", length, sync_block_len);

    let rs = reed_solomon.map(|i| {
        let mut opts = RsOpts::new(i)
            .with_buffer_size(reed_solomon_buffersize)
            .with_correction(reed_solomon_correct)
            .with_detection(reed_solomon_detect || reed_solomon_correct);
        if reed_solomon_virtualfill != 0 {
            opts = opts.with_virtual_fill(reed_solomon_virtualfill);
        }
        if let Some(num) = reed_solomon_threads {
            opts = opts.with_num_threads(num);
        }
        opts
    });

    let cadus = decode_cadus(input, SyncOpts::new(sync_block_len), pn, rs);

    let mut summary = Summary::default();

    let dst = match output {
        Some(path) => Some(File::create(path).context("creating output")?),
        None => None,
    };

    for (payload, integrity) in cadus {
        summary.collect_cadu(&payload, integrity.as_ref());

        let frame = Frame::decode(payload.data());
        if !include.is_empty() && !include.contains(&frame.header.vcid) {
            continue;
        }
        if !exclude.is_empty() && exclude.contains(&frame.header.vcid) {
            continue;
        }
        summary.collect_frame(&frame, integrity.as_ref());
        if let Some(Integrity::Uncorrectable | Integrity::NotCorrected | Integrity::Failed) =
            &integrity
        {
            continue;
        }

        if let Some(mut fp) = dst.as_ref() {
            // fp.write_all(&frame.data[..length])?;
            fp.write_all(&frame.data)?;
        }
    }

    Ok(summary)
}

#[allow(clippy::too_many_arguments)]
pub fn decode<O: AsRef<Path>, S: AsRef<Path>>(
    sc: &Spacecraft,
    input: &str,
    include: Vec<Vcid>,
    exclude: Vec<Vcid>,
    rs_detect: bool,
    rs_correct: bool,
    output: Option<O>,
    summary_path: Option<S>,
) -> Result<()> {
    let input = InputReader::from_str(input)?;

    let (interleave, virtual_fill) = if let Some(ref rs) = sc.framing.reed_solomon {
        (
            u8::try_from(rs.interleave)
                .map_err(|_| anyhow!("invalid rs interleave; must be 0 ... 255"))?,
            rs.virtual_fill_length,
        )
    } else {
        (0, 0)
    };
    let summary = frame_aos(
        input,
        sc.framing.length,
        sc.framing.pseudo_noise.is_some(),
        if interleave == 0 {
            None
        } else {
            Some(interleave)
        }, // only do rs if interleave set
        rs_detect,
        rs_correct,
        virtual_fill,
        None,
        100,
        include,
        exclude,
        output.as_ref(),
    )?;

    if let Some(path) = summary_path {
        let content = render_json_summary(&summary).context("rendering summary")?;
        fs::write(path, content).context("writing JSON summary")?;
    }
    write_text_summary(stdout(), &summary)
}

pub fn render_json_summary(summary: &Summary) -> Result<String> {
    serde_json::to_string_pretty(&summary).context("serde")
}

const TEXT_TEMPLATE: &str = r#"======================================================================================================
CADUs:         {{ summary.total_cadus }}
CADU Bytes:    {{ summary.cadu_bytes }}
Frames:        {{ summary.total_frames }}
Bytes:         {{ summary.total_bytes }}
Missing:       {{ summary.missing_frames}}
Duplicate:     {{ summary.duplicate_frames }}
Corrected:     {{ summary.corrected }}
Uncorrectable: {{ summary.uncorrectable }}
Ok:            {{ summary.ok }}
Error:         {{ summary.error }}
NotPerformed:  {{ summary.not_performed }}
------------------------------------------------------------------------------------------------------
VCID  Frames      Bytes       Missing     Corrected   Uncorr.     Ok          Error       NotPerf.
------------------------------------------------------------------------------------------------------
{{ #each vcids }}
{{ lpad 4 this.vcid }}
{{~ lpad 12 this.total_frames }}
{{~ lpad 12 this.total_bytes }}
{{~ lpad 12 this.missing_frames }}
{{~ lpad 12 this.corrected }}
{{~ lpad 12 this.uncorrectable }}
{{~ lpad 12 this.ok }}
{{~ lpad 12 this.error }}
{{~ lpad 12 this.not_performed }}
{{/each}}
"#;

pub fn write_text_summary<W: Write>(mut w: W, summary: &Summary) -> Result<()> {
    let mut hb = crate::render::engine();
    assert!(hb.register_template_string("main", TEXT_TEMPLATE).is_ok());

    let mut ordered_vcids: Vec<Info> = summary.vcids.values().cloned().collect();
    ordered_vcids.sort_unstable_by_key(|a| a.vcid);

    #[derive(Debug, Serialize)]
    struct Data {
        vcids: Vec<Info>,
        summary: Summary,
    }

    let content = hb
        .render(
            "main",
            &Data {
                vcids: ordered_vcids,
                summary: summary.clone(),
            },
        )
        .context("rendering text")?;
    w.write_all(content.as_bytes()).context("writing tempalte")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_counts_cadus_and_frames_separately() {
        let payload = Payload::new(&[0u8; 892])
            .with_asm(&[0u8; 4])
            .with_parity(&[0u8; 124]);
        let frame = Frame::decode(payload.data());

        let mut summary = Summary::default();
        summary.collect_cadu(&payload, None);
        summary.collect_frame(&frame, None);

        assert_eq!(summary.total_cadus, 1);
        assert_eq!(summary.cadu_bytes, payload.cadu_len());
        assert_eq!(summary.total_frames, 1);
        assert_eq!(summary.total_bytes, 892);
    }

    #[test]
    fn summary_tallies_integrity_per_vcid() {
        let frame_for = |vcid: u16| {
            let mut data = vec![0u8; 892];
            data[1] = vcid as u8; // any value that decodes to a distinct VCID
            Frame::decode(&data)
        };
        let f1 = frame_for(1);
        let f6 = frame_for(6);
        let (v1, v6) = (f1.header.vcid, f6.header.vcid);
        assert_ne!(v1, v6);

        let mut summary = Summary::default();
        summary.collect_frame(&f1, Some(&Integrity::Corrected));
        summary.collect_frame(&f6, Some(&Integrity::Ok));
        summary.collect_frame(&f6, Some(&Integrity::NotCorrected));

        assert_eq!(summary.vcids[&v1].integrity.corrected, 1);
        assert_eq!(summary.vcids[&v6].integrity.ok, 1);
        assert_eq!(summary.vcids[&v6].integrity.uncorrectable, 1);
        // global counters come from collect_cadu only
        assert_eq!(summary.integrity.ok, 0);
    }
}
