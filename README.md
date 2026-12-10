# rvisa

A pure Rust implementation of the VISA (Virtual Instrument Software Architecture) specification for communicating with test and measurement instruments.

## Features

- **Pure Rust** - No C dependencies or bindings to NI-VISA/Keysight VISA
- **Async-first** - Built on Tokio for efficient async I/O
- **USB TMC** - Full USB Test & Measurement Class support via `nusb`, including USB488 trigger/status-byte and termination-character reads
- **Resource discovery** - Automatic detection of connected USB instruments (network discovery not yet implemented)
- **VISA resource strings** - Strict parsing of USB, TCPIP (including bracketed IPv6 hosts), GPIB and ASRL resource strings (`USB0::0x1234::0x5678::SERIAL::INSTR`)
- **Pattern matching** - Find resources with VISA search expressions (`USB?*::INSTR`, `(USB|GPIB)[0-9]+::?*`)

## Supported Interfaces

| Interface | Status | Backend |
|-----------|--------|---------|
| USB TMC / USB488 | Working | `nusb` |
| TCP/IP raw socket / INSTR | Partial — open/read/write only, no discovery | `tokio::net` |
| TCP/IP (VXI-11, HiSLIP) | Planned | - |
| Serial (RS-232) | Planned | `tokio-serial` |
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

### Reading Binary Data

For waveforms and other binary data:

```rust
// Query raw bytes (e.g., waveform data)
let data = instr.query_bytes(":WAVeform:DATA?", 64 * 1024).await?;

// Parse TMC header if present (#NXXXXXX format)
let samples = if data.first() == Some(&b'#') {
    let n = (data[1] as char).to_digit(10).unwrap_or(0) as usize;
    &data[2 + n..]
} else {
    &data[..]
};
```

## Examples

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
│   ├── interface/      # Abstract device interface
│   ├── attribute/      # VISA attributes
│   ├── types/          # Status codes, types
│   └── error.rs        # Error handling
└── examples/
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
| Cross-platform | Linux (more planned) | Windows, Linux, macOS |
| Interface coverage | USB TMC | All interfaces |

## License

Licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
- MIT License ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.

## Contributing

Contributions are welcome. Please open an issue or pull request on GitHub.
