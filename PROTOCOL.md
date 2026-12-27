# Logo upload protocol

This document describes the serial protocol used to burn custom logos into
the driver board of the FunnyPlaying **AGB IPS MAX** display kit.

It was reverse-engineered from the vendor's Windows tool `LogoUpdater.exe`
(Delphi 32-bit PE):

- static analysis in Ghidra (disassembly and decompilation) of the build
  from the vendor's tutorial page (SHA-256
  `6ca4382ed6619ea9ceb9ac9b51dd96669e1e2aeae1c2d2cdee84b4f80022e4da`)
  and of the current build from the product page, `logo upload tool
  ver:0.04` (SHA-256
  `b90af5e33d2b7bae82e6ee53a3eea2c52cbab405318ed0adc40a32474caa7cd4`).
  The two builds transmit a byte-identical wire format.
- running the original tool under Wine with its COM port mapped to a Linux
  PTY pair and capturing every byte it wrote (see
  [Verification](#verification)).

The protocol has not been validated against physical hardware in this
repository.

## Serial settings

The app's `TComm` component is configured as:

- **115200 baud**
- **8 data bits, no parity, 1 stop bit**
- **no flow control** (no XON/XOFF, no CTS/DSR)
- **DTR disabled, RTS disabled**

On Windows the app prefixes the selected port with `//./`, e.g. `COM2` becomes
`//./COM2`.

## Packet

All multi-byte integers are big-endian.

### 1. Command (4 bytes)

| Offset | Value | Meaning |
|---|---|---|
| 0 | `0xAA` | Start byte |
| 1 | `0x50 + slot` | Logo slot; slot 1 -> `0x51`, slot 10 -> `0x5A` |
| 2 | `len >> 8` | High byte of total data length |
| 3 | `len & 0xFF` | Low byte of total data length |

`len` is **12 + RLE data length**: the 12-byte palette header plus the encoded
image.

### Slots

The vendor's current build populates the logo-index combobox in `FormCreate`
with exactly the literals `"1"` through `"10"` (strings at
`0x46051C`..`0x460588`), and this CLI accepts `--slot` 1-10. Slot selection is
a **blind write**: the command byte is computed as `0x50 + slot` with no probe,
query, or range check, and there is no command that enumerates usable slots
(see [No slot enumeration or other serial commands](#no-slot-enumeration-or-other-serial-commands)).

After sending the command, wait for the screen to send the byte **`'U'`**
(`0x55`).

### 2. Data

The data is sent in **128-byte chunks**. After each chunk, wait for an
**`'U'`** before sending the next chunk. The final chunk may be shorter than
128 bytes.

The data consists of:

#### 2.1 Palette header (12 bytes)

Four colors, each stored as **B, G, R**:

```
B0 G0 R0  B1 G1 R1  B2 G2 R2  B3 G3 R3
```

Colors are ordered by first appearance while scanning the image left-to-right,
top-to-bottom. Unused palette slots are sent as `00 00 00`.

The original tool keeps the 4 palette entries in a static buffer and only
overwrites the entries it uses. When several images are uploaded in one
process, unused slots can therefore contain colors left over from the previous
image. This is harmless because no run ever references an unused index, and a
freshly started tool sends zeros. This reimplementation always sends zeros for
unused slots.

#### 2.2 RLE image data

One byte per run of consecutive pixels of the same palette index:

```
bit 7 6 5 4 3 2 1 0
    +-+-+-----------+
    | color |  run    |
    +-+-+-----------+
```

- Bits 7..6: palette index, 0..3.
- Bits 5..0: number of pixels in the run, **1..63**.

Runs longer than 63 pixels are split into multiple bytes. The original encoder
flushes a run when the 6-bit length reaches 63, so a long run of, for example,
64 pixels becomes two bytes: 63 pixels followed by 1 pixel. It never emits a
run length of 0.

The image is scanned in row-major order: y from 0 (top) to 79, and for each y,
x from 0 (left) to 959.

## Acknowledgement

The screen acknowledges with **`'U'`** (`0x55`) bytes. There is no checksum
and no commit command in the observed code; the last `'U'` is the completion
acknowledgement.

What the vendor's tool does: the serial receive handler stores only the
*newest* received byte in a single field (`form+0x32C` in the tutorial build,
`form+0x334` in the current build); after each write it spins until that byte
is `'U'`, and non-`'U'` bytes are logged to the status line. Extra `'U'` bytes
beyond the first simply overwrite that field. Its inter-block pacing comes
from the UI event loop (in the current build, an explicit `Sleep(100)` after
each full 128-byte block).

What this tool does: after each write it waits for the **full
acknowledgement burst** — up to one `'U'` per sent byte, plus one after the
final block, in case the firmware appends a completion byte — before sending
the next 128-byte chunk. Waiting for only the first `'U'` would let the host
post the next block while the screen is still receiving the previous one; the
screen's receive buffer would then overflow, bytes would be dropped, and the
rendered image would be corrupted even though every write reported success.
Because the vendor's own tool is satisfied by a single `'U'` per write, the
wait also ends early as soon as the line has been quiet for `--ack-settle-ms`
(default 100 ms) after at least one `'U'`, so firmware that acknowledges once
per block still completes. `--ack-timeout` (default 5 s) bounds the case where
nothing is acknowledged at all.

## Reference sequence

For a slot-1 image whose encoded data is 3309 bytes (`len` = 3321 = `0x0CF9`),
as captured from the original tool:

```
host -> AA 51 0C F9
host <- U
host -> first 128 bytes of [palette + RLE]
host <- U
host -> next 128 bytes
host <- U
...
host -> final chunk (121 bytes)
host <- U
```

That is 25 full 128-byte chunks plus one 121-byte chunk, 26 chunks in total.

## Size limit

The original encoder uses a 4080-byte (`0xFF0`) output buffer. When the encoded
data exceeds it, the Windows app reports:

> Data len : N, should be less than 4000.

and refuses to upload. This tool enforces the same 4080-byte hard limit and
warns at 4000 bytes.

## Verification

The original tool was executed under Wine with its COM port mapped to a Linux
PTY pair, and the bytes it wrote were captured while a helper answered `'U'` on
the other end. For the three sample images from the original archive the
captured stream was:

| Image | Command | `len` | RLE bytes | Payload |
|---|---|---|---|---|
| `gbalogo960x80.bmp` | `AA 51 0C F9` | 3321 | 3309 | palette + 3309 bytes |
| `gbalogo960x80_1.bmp` | `AA 51 0A EF` | 2799 | 2787 | palette + 2787 bytes |
| `gbalogo960x80_2.bmp` | `AA 51 0A 11` | 2577 | 2565 | palette + 2565 bytes |

For all three images the RLE stream produced by this reimplementation is
byte-for-byte identical to the captured stream. The palette comparison also
confirmed the B, G, R byte order and the first-seen palette ordering.

## Current official build (0.04)

The build linked from the current product page
(`funnyplaying.com/products/agb-ips-max-display-kit`) was analyzed the same
way and is the same protocol with host-side-only differences:

- **Wire format unchanged.** The upload entry point (`btnstartClick`,
  `0x46094C`) sends the same 4-byte command (`AA`, `0x50 + slot`, big-endian
  `12 + RLE`), the same 12-byte BGR palette, the same `(index << 6) | run`
  RLE, and the same 128-byte chunking. The receive handler
  (`CommReceiveData`, `0x460D34`) stores the newest byte in `form+0x334` and
  the upload loop tests that one byte for `'U'`.
- **10 slots.** The combobox contains exactly `"1"`..`"10"`
  (see [Slots](#slots)).
- **Explicit pacing.** After each full 128-byte block the loop executes
  `Sleep(100)` (`push $0x64` at `0x460BEC`) before waiting for the `'U'`.
  This tool instead drains the full acknowledgement burst with the
  quiet-line fallback (see [Acknowledgement](#acknowledgement)).
- **`save to file` button** (`bsavetofileClick`, `0x460E48`). Writes the raw
  12-byte palette plus the RLE data to a file with no `AA`/slot/length header
  — i.e. exactly this tool's `Logo::packet()` payload.
- **No other serial commands.** See below.

## No slot enumeration or other serial commands

The executable has no request/response protocol beyond the upload stream and
the `'U'` acknowledgements. It never asks the screen which slots exist, and it
has no read, dump, verify, EEPROM/flash, or status command.

Evidence from the tutorial build:

- `TForm1` has only six published methods: `FormCreate` (`0x460218`),
  `refreashcommClick` (`0x460500`), `loadpicClick` (`0x46052C`),
  `btnstartClick` (`0x4608A0`), `CommReceiveData` (`0x460C70`), and
  `FormClose` (`0x460D20`). The DFM form contains no menu, timer, or second
  serial component.
- All serial output goes through one `TComm.WriteCommData` routine at
  `0x45DF64`. The entire executable has exactly three call sites for it, all
  inside `btnstartClick`:
  - `0x4609F2`: the 4-byte command header (`AA`, `0x50 + slot`, big-endian
    total length),
  - `0x460B27`: each full 128-byte data block,
  - `0x460B8C`: the final partial data block.
- Serial input arrives only through `CommReceiveData`, which stores the newest
  byte into `form+0x32C` (`0x460C8D`-`0x460C8F`), logs non-`'U'` bytes to the
  memo, and returns. The upload routine only tests whether that byte is
  `0x55` (`0x460A07`, `0x460B3C`, `0x460BA1`); it never parses a reply.
- `refreashcommClick` only enumerates Windows COM ports for the port dropdown.
  It has nothing to do with logo slots.

The current build has the same single upload path (see
[Current official build (0.04)](#current-official-build-004)): one entry point
drives the command header, the 128-byte blocks, and the final partial block,
and the only incoming bytes examined are the `'U'` acknowledgements.

## Acknowledgement, decompiled

The upload routine of the tutorial build is at `0x004608A0` and the serial
receive event handler is at `0x00460C70`. Decompiled with Ghidra 12.1.4:

```c
/* 0x004608A0 - command phase */
uStack_c = 0xaa;
cStack_b = (**(code **)(**(int **)(iStack_8 + 0x318) + 0xcc))();  /* combo index */
cStack_b = cStack_b + 'Q';                                        /* 0x51 + index */
uStack_a = (undefined1)(uStack_10 >> 8);                          /* total length, high */
uStack_9 = (undefined1)uStack_10;                                 /* total length, low */
*(undefined1 *)(iStack_8 + 0x32c) = 0;
while (!send(comm, &uStack_c, 4)) ProcessMessages();
while (*(char *)(iStack_8 + 0x32c) != 'U') ProcessMessages();

/* data phase: one block of 128 bytes at a time */
do {
  *(undefined1 *)(iStack_8 + 0x32c) = 0;
  while (!send(comm, block, 0x80)) ProcessMessages();
  while (*(char *)(iStack_8 + 0x32c) != 'U') ProcessMessages();
  block += 0x80;
} while (--blocks);

/* final short block */
if (remainder) {
  *(undefined1 *)(iStack_8 + 0x32c) = 0;
  while (!send(comm, block, remainder)) ProcessMessages();
  while (*(char *)(iStack_8 + 0x32c) != 'U') ProcessMessages();
}
```

`0x00460C70` is the receive handler:

```c
bVar1 = *param_3;                    /* byte just received */
*(byte *)(param_1 + 0x32c) = bVar1;  /* only the latest byte is kept */
if (bVar1 == 0x55) {
    status("...");
} else {
    status("Received: 0x%.2x", bVar1);
}
```
