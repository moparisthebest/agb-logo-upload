# agb-logo-upload

A cross-platform command-line replacement for the Windows-only
`LogoUpdater.exe` that ships with the FunnyPlaying AGB IPS MAX logo screen.
It reads a **960 x 80 BMP** with **at most 4 distinct colors** and uploads it
over the screen's USB serial port.

The wire format was reverse-engineered from the vendor's `LogoUpdater.exe`:
the binary was analyzed statically in Ghidra and then run under Wine on a
virtual serial port with every byte it writes captured. See
[PROTOCOL.md](PROTOCOL.md) for the protocol and the verification details.

Licensed under AGPL v3 (see [LICENSE.md](LICENSE.md)).

## Build

```sh
cargo build --release
```

The binary is `target/release/agb-logo-upload`.

## Usage

```sh
# Auto-detect the only USB serial port and write to slot 1
agb-logo-upload logo.bmp

# Explicit port and slot
agb-logo-upload logo.bmp --port /dev/ttyACM0 --slot 3

# Windows
agb-logo-upload logo.bmp --port COM5 --slot 3

# Inspect the packet without touching the device
agb-logo-upload logo.bmp --dry-run --hex

# Show available serial ports
agb-logo-upload --list
```

Run `agb-logo-upload --help` for all options.

### Options

| Option | Default | Meaning |
|---|---|---|
| `IMAGE.bmp` | required | 960 x 80 BMP, at most 4 distinct colors |
| `-p, --port` | auto-detect | Serial device (`/dev/ttyACM0`, `COM5`, ...) |
| `-s, --slot` | `1` | Logo slot, 1-10 |
| `-b, --baud` | `115200` | Serial baud rate |
| `--ack-timeout` | `5` | Seconds to wait for the `U` acknowledgements |
| `--ack-settle-ms` | `100` | Quiet time that ends the acknowledgement burst after each write |
| `--dry-run` | off | Build and describe the packet only |
| `--hex` | off | With `--dry-run`, dump the packet bytes |
| `-l, --list` | off | List serial ports |
| `-v, --verbose` | off | Show command/chunk/ack progress |

## Image rules

- Exactly **960 x 80** pixels.
- At most **4 distinct RGB colors**. The colors are sent in the order they are
  first encountered scanning left-to-right, top-to-bottom.
- The original tool limits the run-length-encoded payload to its 4080-byte
  buffer and documents 4000 bytes as the practical limit. Images with too many
  color changes are rejected with a message.

The three sample images from the original archive are in `samples/`.

## Tests

```sh
cargo test
```

The tests check the RLE encoder, decode every sample packet back to its source
pixels to prove the encoding is lossless, and verify that the three bundled
sample BMPs produce packets byte-for-byte identical to the output captured from
the original Windows tool (3309, 2787, and 2565 bytes of RLE data; SHA-256
hashes of the complete packets are asserted).

## Notes

- The original app hard-codes 115200 8N1, no flow control, DTR/RTS disabled.
  This tool uses the same settings.
- The screen acknowledges with `U` (0x55) bytes. The vendor's tool is
  satisfied by the first `U` after each write; this tool waits for the full
  acknowledgement burst after each 128-byte block (up to one `U` per sent
  byte, plus one after the final block) with a quiet-line fallback, so the
  next block can never overrun the screen's receive buffer. See
  `PROTOCOL.md` for the details.
- The original app prepends `//./` to the selected COM port name on Windows;
  this is handled by the serial library here.
- Slot selection is a blind write: the protocol has no slot query, read,
  verify, or status command. The vendor's current tool offers exactly slots
  1-10, which is the range this tool accepts.
- The vendor's current product-page build (`logo upload tool ver:0.04`)
  transmits the same wire format; it adds a 100 ms pause after each full
  128-byte block and a "save to file" button that writes the raw palette plus
  RLE data, which is exactly this tool's payload format.
- This is an independent reimplementation, not affiliated with FunnyPlaying.
