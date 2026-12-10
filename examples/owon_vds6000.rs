//! Example: OWON VDS6000 Series PC Oscilloscope
//!
//! This example demonstrates how to communicate with OWON VDS6000 Series
//! PC Oscilloscopes (VDS6102/A, VDS6102P, VDS6074/A, VDS6104/A, VDS6104P)
//! using the rvisa library over USB TMC.
//!
//! # Requirements
//!
//! - OWON VDS6000 Series oscilloscope connected via USB
//! - On Linux, you may need udev rules for USB access without root
//!
//! # Usage
//!
//! ```sh
//! cargo run --example owon_vds6000
//! ```

use rvisa::prelude::*;
use std::time::Duration;

/// OWON USB Vendor ID
const OWON_VID: u16 = 0x5345;

#[tokio::main]
async fn main() -> rvisa::Result<()> {
    println!("OWON VDS6000 Series Example");
    println!("===========================\n");

    // Open the default resource manager
    let rm = DefaultRM::open().await?;

    // Find USB instruments
    println!("Searching for USB instruments...");
    let mut finder = rm.find_resources("USB?*::INSTR").await?;

    let mut found_device = None;
    while let Some(rsrc) = finder.next().await {
        let rsrc_str = rsrc.to_resource_string();
        println!("  Found: {}", rsrc_str);

        // Check if this is an OWON device (manufacturer_id is the USB vendor ID)
        if let ResourceAddress::Usb(ref usb_addr) = rsrc
            && usb_addr.manufacturer_id == OWON_VID
        {
            println!("    -> This is an OWON device!");
            found_device = Some(rsrc);
        }
    }

    // Use the first OWON device found, or prompt for manual entry
    let resource_string = match found_device {
        Some(addr) => addr.to_resource_string(),
        None => {
            println!("\nNo OWON device found automatically.");
            println!("If you know the resource string, you can modify this example.");
            println!("Example: USB0::0x5345::0x1234::SERIAL::INSTR");
            return Ok(());
        }
    };

    println!("\nOpening device: {}", resource_string);
    let instr = rm.open_resource(&resource_string).await?;

    // Set a reasonable timeout (5 seconds = 5000 ms)
    instr.set_timeout(5000).await;

    // Query device identification
    println!("\n--- Device Identification ---");
    let idn = instr.query("*IDN?").await?;
    println!("*IDN?: {}", idn.trim());

    // Reset the device to known state (optional)
    println!("\n--- Resetting device ---");
    instr.write(b"*RST\n").await?;
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Query and display current horizontal scale
    println!("\n--- Horizontal Settings ---");
    let h_scale = instr.query(":HORIzontal:SCALe?").await?;
    println!("Horizontal Scale: {} s/div", h_scale.trim());

    // Set horizontal scale to 1ms/div
    println!("Setting horizontal scale to 1ms/div...");
    instr.write(b":HORIzontal:SCALe 1E-3\n").await?;
    tokio::time::sleep(Duration::from_millis(100)).await;

    let h_scale = instr.query(":HORIzontal:SCALe?").await?;
    println!("New Horizontal Scale: {} s/div", h_scale.trim());

    // Configure Channel 1
    println!("\n--- Channel 1 Settings ---");

    // Turn on channel 1
    instr.write(b":CH1:DISPlay ON\n").await?;

    // Set vertical scale to 1V/div
    instr.write(b":CH1:SCALe 1\n").await?;

    // Set DC coupling
    instr.write(b":CH1:COUPling DC\n").await?;

    // Query channel settings
    let ch1_scale = instr.query(":CH1:SCALe?").await?;
    let ch1_coupling = instr.query(":CH1:COUPling?").await?;
    let ch1_probe = instr.query(":CH1:PROBe?").await?;

    println!("CH1 Scale: {} V/div", ch1_scale.trim());
    println!("CH1 Coupling: {}", ch1_coupling.trim());
    println!("CH1 Probe: {}x", ch1_probe.trim());

    // Configure trigger
    println!("\n--- Trigger Settings ---");

    // Set trigger source to CH1
    instr.write(b":TRIGger:EDGe:SOURce CH1\n").await?;

    // Set trigger level to 0V
    instr.write(b":TRIGger:EDGe:LEVel 0\n").await?;

    // Set trigger slope to rising
    instr.write(b":TRIGger:EDGe:SLOPe RISE\n").await?;

    let trig_source = instr.query(":TRIGger:EDGe:SOURce?").await?;
    let trig_level = instr.query(":TRIGger:EDGe:LEVel?").await?;
    let trig_slope = instr.query(":TRIGger:EDGe:SLOPe?").await?;

    println!("Trigger Source: {}", trig_source.trim());
    println!("Trigger Level: {} V", trig_level.trim());
    println!("Trigger Slope: {}", trig_slope.trim());

    // Start acquisition
    println!("\n--- Acquisition ---");
    println!("Starting acquisition...");
    instr.write(b":RUN\n").await?;
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Wait for trigger and acquisition
    println!("Waiting for trigger...");
    tokio::time::sleep(Duration::from_secs(1)).await;

    // Take some measurements
    println!("\n--- Measurements (Channel 1) ---");

    // Enable measurements
    let measurements = [
        (":MEASure:FREQuency? CH1", "Frequency"),
        (":MEASure:PERiod? CH1", "Period"),
        (":MEASure:VMAX? CH1", "Vmax"),
        (":MEASure:VMIN? CH1", "Vmin"),
        (":MEASure:VPP? CH1", "Vpp"),
        (":MEASure:VAVG? CH1", "Vavg"),
        (":MEASure:VRMS? CH1", "Vrms"),
    ];

    for (cmd, name) in measurements {
        match instr.query(cmd).await {
            Ok(value) => println!("{}: {}", name, value.trim()),
            Err(e) => println!("{}: Error - {}", name, e),
        }
    }

    // Acquire waveform data
    println!("\n--- Waveform Data ---");

    // Set waveform source
    instr.write(b":WAVeform:SOURce CH1\n").await?;

    // Set data format (ASCII for easier parsing)
    instr.write(b":WAVeform:FORMat ASCii\n").await?;

    // Get waveform preamble (contains scale info)
    let preamble = instr.query(":WAVeform:PREamble?").await?;
    println!("Waveform Preamble: {}", preamble.trim());

    // Get a limited number of points for the example
    instr.write(b":WAVeform:POINts 100\n").await?;

    // Query waveform data
    println!("\nAcquiring waveform data (100 points)...");
    let waveform = instr.query(":WAVeform:DATA?").await?;

    // Parse and display first few data points
    let data_str = waveform.trim();
    if data_str.starts_with('#') {
        // TMC header format: #NXXXXXX where N is number of digits, X is byte count
        if let Some(start) = data_str.find(|c: char| c != '#' && !c.is_ascii_digit()) {
            let data_values: Vec<&str> = data_str[start..].split(',').collect();
            println!("Received {} data points", data_values.len());
            println!(
                "First 10 values: {:?}",
                &data_values[..data_values.len().min(10)]
            );
        }
    } else {
        // Direct comma-separated values
        let data_values: Vec<&str> = data_str.split(',').collect();
        println!("Received {} data points", data_values.len());
        if !data_values.is_empty() {
            println!(
                "First 10 values: {:?}",
                &data_values[..data_values.len().min(10)]
            );
        }
    }

    // Stop acquisition
    println!("\n--- Stopping Acquisition ---");
    instr.write(b":STOP\n").await?;
    println!("Acquisition stopped.");

    // Auto-scale (optional - useful for unknown signals)
    // println!("\n--- Auto Scale ---");
    // instr.write(b":AUTOSet\n").await?;
    // tokio::time::sleep(Duration::from_secs(2)).await;
    // println!("Auto-scale complete.");

    println!("\n=== Example Complete ===");

    Ok(())
}

/// Parse waveform data from OWON VDS6000
///
/// The waveform data format is:
/// - ASCII: comma-separated values
/// - Binary: TMC header (#NXXXXXX) followed by raw bytes
#[allow(dead_code)]
fn parse_waveform_data(data: &str) -> Vec<f64> {
    let mut values = Vec::new();

    // Check for TMC header
    let data_str = if data.starts_with('#') {
        // Skip TMC header: #N followed by N digits
        if let Some(n) = data.chars().nth(1).and_then(|c| c.to_digit(10)) {
            let header_len = 2 + n as usize;
            if data.len() > header_len {
                &data[header_len..]
            } else {
                data
            }
        } else {
            data
        }
    } else {
        data
    };

    // Parse comma-separated values
    for value_str in data_str.split(',') {
        if let Ok(v) = value_str.trim().parse::<f64>() {
            values.push(v);
        }
    }

    values
}

/// Example: Configure for 1kHz sine wave measurement
#[allow(dead_code)]
async fn configure_for_1khz_sine(instr: &Session) -> rvisa::Result<()> {
    // Set timebase for ~2 cycles at 1kHz
    instr.write(b":HORIzontal:SCALe 500E-6\n").await?; // 500us/div

    // Configure channel 1 for typical 1Vpp signal
    instr.write(b":CH1:SCALe 0.5\n").await?; // 500mV/div
    instr.write(b":CH1:OFFSet 0\n").await?;
    instr.write(b":CH1:COUPling AC\n").await?;

    // Set trigger
    instr.write(b":TRIGger:EDGe:SOURce CH1\n").await?;
    instr.write(b":TRIGger:EDGe:LEVel 0\n").await?;
    instr.write(b":TRIGger:EDGe:SLOPe RISE\n").await?;

    Ok(())
}

/// Example: Read and save screenshot (if supported)
#[allow(dead_code)]
async fn save_screenshot(instr: &Session, filename: &str) -> rvisa::Result<()> {
    // Note: Screenshot command may vary by firmware version
    // This is a placeholder - check your specific device's commands
    // The response is binary (an IEEE 488.2 block containing a BMP), so it
    // must be read as bytes rather than as a UTF-8 string.
    let data = instr
        .query_bytes(":DISPlay:DATA? BMP", 4 * 1024 * 1024)
        .await?;

    // Strip the definite-length block header (#<n><len...>) if present.
    let payload = match data.first() {
        Some(b'#') => {
            let n = data
                .get(1)
                .and_then(|d| (*d as char).to_digit(10))
                .unwrap_or(0) as usize;
            data.get(2 + n..).unwrap_or(&[])
        }
        _ => &data[..],
    };

    std::fs::write(filename, payload)?;
    println!("Saved {} bytes to {}", payload.len(), filename);

    Ok(())
}
