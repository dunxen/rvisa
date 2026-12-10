# rvisa

A pure Rust implementation of the VISA (Virtual Instrument Software Architecture) specification for communicating with test and measurement instruments.

## Features

- **Pure Rust** - No C dependencies or bindings to NI-VISA/Keysight VISA
- **Async-first** - Built on Tokio for efficient async I/O
- **USB TMC** - Full USB Test & Measurement Class support via `nusb`, including USB488 trigger/status-byte and termination-character reads
- **Resource discovery** - USB instruments and serial ports, plus opt-in LAN discovery (VXI-11 broadcast and mDNS/DNS-SD, as LXI instruments use)
- **VISA resource strings** - Strict parsing of USB, TCPIP (including bracketed IPv6 hosts), GPIB and ASRL resource strings (`USB0::0x1234::0x5678::SERIAL::INSTR`)
- **Pattern matching** - Find resources with VISA search expressions (`USB?*::INSTR`, `(USB|GPIB)[0-9]+::?*`)

## Supported Interfaces

| Interface | Status | Backend |
|-----------|--------|---------|
| USB TMC / USB488 | Working | `nusb` |
| TCP/IP VXI-11 (`TCPIP::host[::inst0]::INSTR`) | Working — read/write, clear, trigger, status byte | built-in ONC RPC |
| TCP/IP raw socket (`TCPIP::host::port::SOCKET`) | Working | `tokio::net` |
| TCP/IP HiSLIP (`TCPIP::host::hislip0[,port]::INSTR`) | Working — read/write, device clear, trigger, status byte | built-in |
| Serial (`ASRL1::INSTR`, `ASRL/dev/ttyUSB0::INSTR`) | Working — read/write, clear, port settings | `tokio-serial` |
| GPIB | Planned | - |

## Installation

Add to your `Cargo.toml`:

```toml
[dependencies]
rvisa = "0.1"
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
```

The minimum supported Rust version (MSRV) is **1.88**.

### Linux USB Permissions

On Linux, you may need udev rules for USB access without root:

```bash
# /etc/udev/rules.d/99-usbtmc.rules
SUBSYSTEM=="usb", ATTR{bInterfaceClass}=="fe", ATTR{bInterfaceSubClass}=="03", MODE="0666"
```

Or for a specific vendor (e.g., OWON devices):

```bash
SUBSYSTEM=="usb", ATTR{idVendor}=="5345", MODE="0666"
```

Reload rules: `sudo udevadm control --reload-rules && sudo udevadm trigger`

### USB resource strings

- The serial number must match the device's exactly. Devices without a serial
  number are listed, and matched, as serial number `0`.
- Discovery reads the descriptors the OS has cached, so it lists devices even
  when you don't have permission to open them; opening one then fails with
  `ERROR_NPERMISSION`.
- If an I/O operation times out, the transfer is aborted using the USBTMC
  abort sequence before the next operation, so a late response is never
  returned as the answer to a later query.

### Serial resource strings

- `ASRLn::INSTR` opens `COMn` on Windows and `/dev/ttyS<n-1>` on Linux and
  macOS. A port can also be named directly: `ASRL/dev/ttyUSB0::INSTR`,
  `ASRLCOM3::INSTR`. Discovery lists ports by name on Linux and macOS.
- Ports open at 9600 baud, 8N1, no flow control. Change this with the
  `ASRL_BAUD`, `ASRL_DATA_BITS`, `ASRL_PARITY`, `ASRL_STOP_BITS` and
  `ASRL_FLOW_CNTRL` attributes (values in `rvisa::attribute::asrl`).
- As in VISA, reads end at the termination character (`\n`), which is
  reported as END (`ASRL_END_IN` is `END_TERMCHAR`). Mark/space parity,
  1.5 stop bits, DTR/DSR flow control and break-based END aren't supported.

## Usage

### Basic Example

```rust
use rvisa::prelude::*;

#[tokio::main]
async fn main() -> rvisa::Result<()> {
    // Open the default resource manager
    let rm = DefaultRM::open().await?;

    // Find all USB instruments
    let mut finder = rm.find_resources("USB?*::INSTR").await?;
    while let Some(addr) = finder.next().await {
        println!("Found: {}", addr.to_resource_string());
    }

    // Open a specific instrument
    let instr = rm.open_resource("USB0::0x1234::0x5678::SN001::INSTR").await?;

    // Set timeout
    instr.set_timeout(5000).await;

    // Query device identification
    let idn = instr.query("*IDN?").await?;
    println!("Device: {}", idn.trim());

    // Send commands
    instr.write(b"*RST\n").await?;

    Ok(())
}
```

### Reading Responses

`query`, `read_string` and `read_bytes` always return the *whole* response,
however long it is. A single `read` behaves like VISA's `viRead` and reports
why it stopped:

```rust
let mut buf = [0u8; 256];
let outcome = instr.read(&mut buf).await?;
match outcome.status {
    ReadStatus::End => {}      // the whole message has been read
    ReadStatus::TermChar => {} // stopped at the termination character
    ReadStatus::MaxCount => {} // buffer full: more is waiting, read again
}
```

A `Session` can be shared between tasks (`Arc<Session>`): each `query` holds
the connection for its write and its read, so concurrent queries can't receive
each other's answers.

Commands sent with `write_string` and `query` get a newline appended; change
this with `set_write_termination`. `write` sends bytes exactly as given.

For TCP/IP `SOCKET` resources the termination character (`\n`) is enabled by
default, because a raw socket has no other way to mark the end of a response.

### Reading Binary Data

Waveforms, screenshots and other binary data arrive as IEEE 488.2 blocks
(`#<n><length><data>`). `query_block` reads the whole block and returns just
the data, even if it contains newline bytes:

```rust
let samples: Vec<u8> = instr.query_block(":WAVeform:DATA?").await?;
```

For a response that is already in memory, use `rvisa::ieee488::parse_block`.

### Attributes, locking and closing

Sessions expose VISA attributes by their standard IDs:

```rust
use rvisa::attribute::attrs;

instr.set_attribute(attrs::TMO_VALUE, 5000u32).await?;
let serial = instr.get_attribute(attrs::USB_SERIAL_NUM).await?;
```

`open_resource_with` takes an `OpenOptions` with the `viOpen` access mode
and open timeout. `ViAccessMode::ExclusiveLock` locks the resource as it
opens; `lock_exclusive`/`unlock` do the same on an open session. While one
session holds the lock, I/O through other sessions of the same resource
manager fails with `VI_ERROR_RSRC_LOCKED`. Locks don't extend to other
processes, and shared locks aren't supported.

A session closes its device when the last `Arc<Session>` is dropped, or
straight away with `session.close()` or `rm.close(id)`. The resource manager
doesn't keep sessions alive.

Logging goes through [`tracing`](https://docs.rs/tracing): attach a
subscriber to see opens, closes, clears, USB transfer recovery, commands
written and the size of each response (at
`trace` level).

## Examples

### Listing instruments

Finds USB, serial and LAN instruments and asks each for `*IDN?`:

```bash
cargo run --example list_resources
```

LAN discovery is off by default because it waits for answers. Turn it on by
registering a TCP/IP interface with a timeout, or call
`rvisa::discovery::discover_lan` directly:

```rust
use std::{sync::Arc, time::Duration};
use rvisa::interface::tcpip::TcpIpInterface;

rm.register_interface(Arc::new(
    TcpIpInterface::new().with_discovery(Duration::from_secs(1)),
));
```

### OWON VDS6000 Oscilloscope

A complete example with TUI waveform plotting:

```bash
cargo run --example owon_vds6000_plot
```

Controls:
- `p` - Pause/resume auto-refresh
- `a` - Auto-scale
- `Space` - Run/Stop acquisition
- `q` - Quit

Basic example without TUI:

```bash
cargo run --example owon_vds6000
```

Both follow the VDS6000 Programming Manual (v1.0.4). `:WAVeform:DATA?`
returns a binary packet in an IEEE 488.2 block: 16-bit little-endian samples
for each displayed channel plus the scale and offset they were acquired
with. `examples/owon/mod.rs` parses it and converts samples to volts.

## Architecture

```
rvisa/
├── src/
│   ├── lib.rs          # Public API
│   ├── rm/             # Resource Manager
│   ├── session/        # Session management
│   ├── resource/       # Resource string parsing & patterns
│   ├── usbtmc/         # USB TMC protocol implementation
│   │   ├── mod.rs      # Device connection
│   │   ├── transfer.rs # Bulk message building/parsing
│   │   ├── btag.rs     # bTag generation (1-255)
│   │   └── discovery.rs# USB device enumeration
│   ├── interface/      # Abstract device interface, TCP/IP transport
│   ├── vxi11/          # VXI-11 client (XDR, ONC RPC, core/abort channels)
│   ├── hislip/         # HiSLIP client (IVI-6.1)
│   ├── discovery/      # LAN discovery (VXI-11 broadcast, mDNS)
│   ├── ieee488.rs      # IEEE 488.2 block parsing
│   ├── attribute/      # VISA attributes
│   ├── types/          # Status codes, types
│   └── error.rs        # Error handling
└── examples/
    ├── list_resources.rs    # Find instruments and query *IDN?
    ├── owon/                # VDS6000 waveform packet parsing (shared)
    ├── owon_vds6000.rs      # Basic oscilloscope control
    └── owon_vds6000_plot.rs # TUI waveform display
```

## Comparison with NI-VISA

| Feature | rvisa | NI-VISA |
|---------|-------|---------|
| License | MIT/Apache-2.0 | Proprietary |
| Dependencies | Pure Rust | C runtime, kernel drivers |
| Async support | Native | Polling/callbacks |
| Binary size | Small | Large (~500MB installed) |
| Cross-platform | Linux, macOS, Windows (CI-tested; hardware-tested on Linux) | Windows, Linux, macOS |
| Interface coverage | USB TMC, VXI-11, HiSLIP, raw socket | All interfaces |

## License

Licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
- MIT License ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.

## Contributing

Contributions are welcome. Please open an issue or pull request on GitHub.
