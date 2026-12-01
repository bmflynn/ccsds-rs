use anyhow::Result;
use ccsds::framing::Derandomizer;
use std::{fs::File, io::Write, path::PathBuf};
use tracing::debug;

pub fn synchronize(
    input: PathBuf,
    block_len: usize,
    pn: bool,
    no_asm: bool,
    output: Option<PathBuf>,
    verbose: bool,
) -> Result<()> {
    let reader = File::open(input)?;
    let mut output = match output {
        Some(fpath) => Some(File::create(fpath)?),
        None => None,
    };
    let asm = &ccsds::framing::ASM[..];
    let opts = ccsds::framing::SyncOpts::new(block_len).with_asm(asm);
    let denoiser = ccsds::framing::DefaultDerandomizer;

    for each in ccsds::framing::synchronize(reader, opts) {
        match each {
            Ok(block) => {
                debug!(loc=?block.loc, last=block.last, "found");
                if let Some(f) = output.as_mut() {
                    if !no_asm {
                        f.write_all(block.payload.asm())?;
                    }
                    if pn {
                        let data = denoiser.derandomize(block.payload.data());
                        f.write_all(&data)?;
                        let data = denoiser.derandomize(block.payload.parity());
                        f.write_all(&data)?;
                    } else {
                        f.write_all(block.payload.data())?;
                        f.write_all(block.payload.parity())?;
                    }
                }
                let loc = block.loc;
                if verbose {
                    println!("byte_offset={} bit_offset={}", loc.offset, loc.bit);
                }
            }
            Err(ccsds::Error::Io(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => eprintln!("{e}"),
        }
    }

    Ok(())
}
