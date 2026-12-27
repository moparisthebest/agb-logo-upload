use std::collections::HashSet;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use clap::Parser;
use serialport::{
    ClearBuffer, DataBits, FlowControl, Parity, SerialPort, SerialPortInfo, StopBits,
};

const WIDTH: u32 = 960;
const HEIGHT: u32 = 80;
const PALETTE_BYTES: usize = 4 * 3;
const CHUNK_SIZE: usize = 128;
const MAX_RLE_LEN: usize = 0xFF0; // same buffer limit as the original tool
const READ_TIMEOUT: Duration = Duration::from_millis(100);

/// Upload a 960x80 BMP (at most 4 colors) to a FunnyPlaying AGB logo screen.
#[derive(Debug, Parser)]
#[command(name = "agb-logo-upload", version, about)]
struct Cli {
    /// BMP file to upload (must be 960x80 and use at most 4 distinct colors).
    #[arg(value_name = "IMAGE.bmp")]
    image: Option<std::path::PathBuf>,

    /// Serial port, e.g. /dev/ttyACM0 or COM5. If omitted, auto-detect a single USB serial port.
    #[arg(short, long, value_name = "PORT")]
    port: Option<String>,

    /// Logo slot, 1-10. The vendor's tool offers exactly these ten slots and
    /// writes them blindly: the protocol has no slot query.
    #[arg(short, long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=10))]
    slot: u8,

    /// Serial baud rate.
    #[arg(short, long, default_value_t = 115_200)]
    baud: u32,

    /// Seconds to wait for each 'U' acknowledgement from the screen.
    #[arg(long, default_value_t = 5.0)]
    ack_timeout: f64,

    /// Milliseconds of silence that ends the screen's acknowledgement burst.
    ///
    /// The screen acknowledges received data with 'U' bytes. If it
    /// acknowledges per byte, the uploader waits for the full burst before
    /// sending the next 128-byte block, so it cannot overrun the screen's
    /// receive buffer. If the firmware only acknowledges once per block, this
    /// quiet period ends the wait instead.
    #[arg(long, default_value_t = 100)]
    ack_settle_ms: u64,

    /// Build the packet and print what would be sent, but do not touch the serial port.
    #[arg(long)]
    dry_run: bool,

    /// With --dry-run, also print the complete packet as hex.
    #[arg(long)]
    hex: bool,

    /// List available serial ports and exit.
    #[arg(long)]
    list: bool,

    /// Show per-chunk progress.
    #[arg(short, long)]
    verbose: bool,
}

#[derive(Debug)]
struct Logo {
    /// Colors in first-seen order, in RGB. At most 4 entries.
    palette: Vec<[u8; 3]>,
    /// One byte per run: bits 7..6 = palette index, bits 5..0 = run length (1..=63).
    rle: Vec<u8>,
}

impl Logo {
    fn packet(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(PALETTE_BYTES + self.rle.len());
        for i in 0..4 {
            // The screen receives palette entries as B, G, R.
            let c = self.palette.get(i).copied().unwrap_or([0, 0, 0]);
            out.extend_from_slice(&[c[2], c[1], c[0]]);
        }
        out.extend_from_slice(&self.rle);
        out
    }
}

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();

    if cli.list {
        print_ports()?;
        return Ok(());
    }

    let image = cli
        .image
        .as_ref()
        .context("missing IMAGE.bmp argument (or use --list)")?;

    let logo = load_logo(image)?;
    let packet = logo.packet();
    let total = packet.len();

    if total > u16::MAX as usize {
        bail!("packet is too large for the 16-bit length field: {total} bytes");
    }
    if logo.rle.len() > MAX_RLE_LEN {
        bail!(
            "compressed image data is {} bytes; the screen accepts at most {} bytes. \
             Simplify the image or use fewer color changes.",
            logo.rle.len(),
            MAX_RLE_LEN
        );
    }
    if logo.rle.len() >= 4000 {
        eprintln!(
            "warning: compressed data is {} bytes; the original tool documents 4000 bytes as the practical limit",
            logo.rle.len()
        );
    }

    println!(
        "{}: {}x{}, {} color(s), {} bytes RLE, {} bytes total",
        image.display(),
        WIDTH,
        HEIGHT,
        logo.palette.len(),
        logo.rle.len(),
        total
    );
    for (i, c) in logo.palette.iter().enumerate() {
        println!("  color {i}: #{:02X}{:02X}{:02X}", c[0], c[1], c[2]);
    }

    if cli.dry_run {
        println!(
            "slot {} -> command byte 0x{:02X}",
            cli.slot,
            0x50 + cli.slot
        );
        println!(
            "command: {:02X} {:02X} {:02X} {:02X}",
            0xAA,
            0x50 + cli.slot,
            (total >> 8) as u8,
            total as u8
        );
        println!("data chunks: {}", total.div_ceil(CHUNK_SIZE));
        if cli.hex {
            println!("packet (palette + RLE):");
            println!("{}", hex_dump(&packet));
        }
        return Ok(());
    }

    let port_name = match cli.port {
        Some(p) => p,
        None => choose_port()?,
    };

    upload(
        &port_name,
        cli.baud,
        cli.slot,
        &packet,
        Duration::from_secs_f64(cli.ack_timeout.max(0.1)),
        Duration::from_millis(cli.ack_settle_ms),
        cli.verbose,
    )
    .with_context(|| format!("upload failed on {port_name}"))
}

fn load_logo(path: &std::path::Path) -> Result<Logo> {
    let img = image::open(path)
        .with_context(|| format!("failed to open image {}", path.display()))?
        .to_rgb8();

    if img.width() != WIDTH || img.height() != HEIGHT {
        bail!(
            "image is {}x{}; the screen requires exactly {}x{}",
            img.width(),
            img.height(),
            WIDTH,
            HEIGHT
        );
    }

    let mut palette: Vec<[u8; 3]> = Vec::with_capacity(4);
    let mut indices = Vec::with_capacity((WIDTH * HEIGHT) as usize);

    for pixel in img.pixels() {
        let rgb = [pixel[0], pixel[1], pixel[2]];
        let index = match palette.iter().position(|c| *c == rgb) {
            Some(index) => index,
            None => {
                if palette.len() == 4 {
                    let mut seen = HashSet::new();
                    for p in img.pixels() {
                        seen.insert([p[0], p[1], p[2]]);
                    }
                    let list = seen
                        .iter()
                        .take(8)
                        .map(|c| format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2]))
                        .collect::<Vec<_>>()
                        .join(", ");
                    bail!(
                        "image uses more than 4 colors (found {} colors, including {})",
                        seen.len(),
                        list
                    );
                }
                palette.push(rgb);
                palette.len() - 1
            }
        };
        indices.push(index as u8);
    }

    let rle = rle_encode(&indices);
    Ok(Logo { palette, rle })
}

/// The original tool emits one byte per run of up to 63 pixels:
/// `(palette_index << 6) | run_length`, where run_length is 1..=63.
fn rle_encode(indices: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(indices.len() / 16 + 1);
    let mut i = 0;
    while i < indices.len() {
        let color = indices[i];
        let mut run = 0u8;
        while i < indices.len() && indices[i] == color && run < 63 {
            run += 1;
            i += 1;
        }
        out.push((color << 6) | run);
    }
    out
}

/// Inverse of [`rle_encode`], used by the tests to prove the encoding is lossless.
#[cfg(test)]
fn rle_decode(rle: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for &byte in rle {
        let index = byte >> 6;
        let run = (byte & 0x3F) as usize;
        out.extend(std::iter::repeat_n(index, run));
    }
    out
}

fn upload(
    port_name: &str,
    baud: u32,
    slot: u8,
    packet: &[u8],
    ack_timeout: Duration,
    ack_settle: Duration,
    verbose: bool,
) -> Result<()> {
    let total = packet.len();
    if total > u16::MAX as usize {
        bail!("packet too long: {total} bytes");
    }

    let mut port = serialport::new(port_name, baud)
        .data_bits(DataBits::Eight)
        .parity(Parity::None)
        .stop_bits(StopBits::One)
        .flow_control(FlowControl::None)
        .timeout(READ_TIMEOUT)
        .open()
        .with_context(|| format!("could not open {port_name}"))?;

    // The original tool configures DTR and RTS as disabled.
    let _ = port.write_data_terminal_ready(false);
    let _ = port.write_request_to_send(false);
    let _ = port.clear(ClearBuffer::Input);

    let command = [0xAA, 0x50 + slot, (total >> 8) as u8, total as u8];

    if verbose {
        println!(
            "-> command {:02X} {:02X} {:02X} {:02X}",
            command[0], command[1], command[2], command[3]
        );
    }
    port.write_all(&command)
        .context("failed to write command")?;
    port.flush().context("failed to flush command")?;
    wait_for_acks(&mut *port, 1, ack_timeout, ack_settle, verbose)?;

    let chunks = total.div_ceil(CHUNK_SIZE);
    for (i, chunk) in packet.chunks(CHUNK_SIZE).enumerate() {
        let last = i + 1 == chunks;
        // The screen acknowledges with 'U' bytes. Wait for up to one 'U' per
        // sent byte, plus one after the final block in case the firmware
        // appends a completion byte. Firmware that sends fewer
        // acknowledgements is tolerated by the quiet-line fallback below.
        let expected = chunk.len() + usize::from(last);

        port.write_all(chunk)
            .with_context(|| format!("failed to write chunk {}/{}", i + 1, chunks))?;
        port.flush()
            .with_context(|| format!("failed to flush chunk {}/{}", i + 1, chunks))?;
        if verbose {
            println!(
                "-> chunk {}/{}: {} bytes, waiting for up to {} 'U'",
                i + 1,
                chunks,
                chunk.len(),
                expected
            );
        }
        wait_for_acks(&mut *port, expected, ack_timeout, ack_settle, verbose)?;
    }

    println!("uploaded {} bytes to slot {} successfully", total, slot);
    Ok(())
}

/// Wait for the screen's acknowledgements after one write.
///
/// The screen answers with `'U'` bytes; the vendor's own tool is satisfied by
/// the first `'U'` after each write. This tool waits for up to one `'U'` per
/// byte sent (plus one after the final block, in case the firmware appends a
/// completion byte), because posting the next 128-byte block while the screen
/// is still receiving the previous one can overflow the screen's receive
/// buffer and corrupt the image even though every write reports success.
///
/// The wait ends early as soon as the line has been quiet for `settle` after
/// at least one `'U'`, so firmware that acknowledges once per block still
/// completes; `hard_timeout` bounds the case where nothing is acknowledged at
/// all.
fn wait_for_acks(
    port: &mut dyn SerialPort,
    expected: usize,
    hard_timeout: Duration,
    settle: Duration,
    verbose: bool,
) -> Result<()> {
    let expected = expected.max(1);
    let deadline = Instant::now() + hard_timeout;
    let settle = settle.max(Duration::from_millis(1));

    let mut got = 0usize;
    let mut last_ack = Instant::now();
    let mut byte = [0u8; 1];

    loop {
        if got >= expected {
            break;
        }
        // Once at least one acknowledgement arrived, a quiet line means the
        // firmware is done acknowledging this write.
        if got > 0 && last_ack.elapsed() >= settle {
            break;
        }
        if Instant::now() >= deadline {
            if got > 0 {
                break;
            }
            bail!(
                "timed out after {:.1}s waiting for the 'U' acknowledgement; \
                 check the port, the cable, and that the screen is powered on",
                hard_timeout.as_secs_f64()
            );
        }

        match port.read(&mut byte) {
            Ok(0) => {}
            Ok(_) if byte[0] == b'U' => {
                got += 1;
                last_ack = Instant::now();
                if verbose && got == 1 {
                    println!("<- 'U'");
                }
            }
            Ok(_) => {
                if verbose {
                    println!("<- 0x{:02X} (ignored, waiting for 'U')", byte[0]);
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {}
            Err(err) => return Err(err).context("serial read failed while waiting for 'U'"),
        }
    }

    if verbose && got > 1 {
        println!("<- {} more 'U'", got - 1);
    }
    Ok(())
}

fn choose_port() -> Result<String> {
    let ports = serialport::available_ports().context("could not enumerate serial ports")?;
    if ports.is_empty() {
        bail!("no serial ports found; pass --port /dev/ttyACM0 (or the appropriate device)");
    }

    let mut usb: Vec<&SerialPortInfo> = ports
        .iter()
        .filter(|p| matches!(p.port_type, serialport::SerialPortType::UsbPort(_)))
        .collect();
    if usb.is_empty() {
        usb = ports.iter().collect();
    }

    if usb.len() == 1 {
        let name = usb[0].port_name.clone();
        eprintln!("auto-detected serial port {name}");
        return Ok(name);
    }

    let mut listing = String::new();
    for p in &usb {
        let _ = write!(listing, "\n  {}", describe_port(p));
    }
    bail!("could not auto-detect the screen; pass --port. Available ports:{listing}");
}

fn print_ports() -> Result<()> {
    let ports = serialport::available_ports().context("could not enumerate serial ports")?;
    if ports.is_empty() {
        println!("no serial ports found");
        return Ok(());
    }
    for p in &ports {
        println!("{}", describe_port(p));
    }
    Ok(())
}

fn describe_port(p: &SerialPortInfo) -> String {
    match &p.port_type {
        serialport::SerialPortType::UsbPort(info) => {
            let product = info.product.as_deref().unwrap_or("USB serial");
            let manufacturer = info.manufacturer.as_deref().unwrap_or("unknown vendor");
            format!(
                "{}  [{:04X}:{:04X} {} / {}]",
                p.port_name, info.vid, info.pid, manufacturer, product
            )
        }
        serialport::SerialPortType::PciPort => format!("{}  [PCI]", p.port_name),
        serialport::SerialPortType::BluetoothPort => format!("{}  [Bluetooth]", p.port_name),
        serialport::SerialPortType::Unknown => format!("{}  [unknown]", p.port_name),
    }
}

fn hex_dump(bytes: &[u8]) -> String {
    let mut out = String::new();
    for (i, chunk) in bytes.chunks(16).enumerate() {
        let _ = write!(out, "{:08X}  ", i * 16);
        for b in chunk {
            let _ = write!(out, "{b:02X} ");
        }
        for _ in chunk.len()..16 {
            out.push_str("   ");
        }
        out.push(' ');
        for b in chunk {
            out.push(if (0x20..=0x7E).contains(b) {
                *b as char
            } else {
                '.'
            });
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rle_splits_runs_at_63() {
        assert_eq!(rle_encode(&[0; 63]), vec![0x3F]);
        assert_eq!(rle_encode(&[0; 64]), vec![0x3F, 0x01]);
        assert_eq!(rle_encode(&[0; 126]), vec![0x3F, 0x3F]);
        assert_eq!(rle_encode(&[1, 0, 0, 2, 3]), vec![0x41, 0x02, 0x81, 0xC1]);
    }

    #[test]
    fn rle_round_trips_every_sample() {
        for path in [
            "samples/gbalogo960x80.bmp",
            "samples/gbalogo960x80_1.bmp",
            "samples/gbalogo960x80_2.bmp",
        ] {
            let logo = load_logo(std::path::Path::new(path)).unwrap();
            let indices = rle_decode(&logo.rle);
            assert_eq!(indices.len(), (WIDTH * HEIGHT) as usize, "{path}");

            let img = image::open(path).unwrap().to_rgb8();
            for (i, pixel) in img.pixels().enumerate() {
                let rgb = [pixel[0], pixel[1], pixel[2]];
                assert_eq!(logo.palette[indices[i] as usize], rgb, "{path} pixel {i}");
            }
        }
    }

    /// Expected packet hashes were captured from the original Windows tool
    /// (LogoUpdater.exe) on a virtual serial port.
    #[test]
    fn sample_images_match_the_reference_encoder() {
        use sha2::{Digest, Sha256};

        let cases = [
            (
                "samples/gbalogo960x80.bmp",
                4,
                3309,
                "da490afbd1b6717b5f46d312a026137f7a8208f1c021c060cee9eec6b94acdda",
            ),
            (
                "samples/gbalogo960x80_1.bmp",
                3,
                2787,
                "982705d771f54ad3c3baa57e6dd9d56ddfb905d55822d1018c8fb9089f28538d",
            ),
            (
                "samples/gbalogo960x80_2.bmp",
                2,
                2565,
                "5818c0b6020ca2b686cc131fedcc37f4acdfa395a7de3672fd08b8eec9199fe1",
            ),
        ];
        for (path, colors, rle_len, expected_hash) in cases {
            let logo = load_logo(std::path::Path::new(path)).unwrap();
            assert_eq!(logo.palette.len(), colors, "{path}");
            assert_eq!(logo.rle.len(), rle_len, "{path}");

            let packet = logo.packet();
            assert_eq!(packet.len(), PALETTE_BYTES + rle_len, "{path}");
            let hash = format!("{:x}", Sha256::digest(&packet));
            assert_eq!(hash, expected_hash, "{path}");
        }
    }
}
