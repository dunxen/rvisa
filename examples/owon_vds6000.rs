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

mod owon;
use owon::{OWON_VID, WaveformPacket, parse_measurement};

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
    instr.write_string("*RST").await?;
    tokio::time::sleep(Duration::from_millis(500)).await;

    // The commands below follow the VDS6000 Programming Manual v1.0.4.
    // Scales are discrete values with units, such as "1ms" and "500mv".
    println!("\n--- Horizontal Settings ---");
    let h_scale = instr.query(":HORIzontal:SCALe?").await?;
    println!("Horizontal Scale: {}/div", h_scale.trim());

    println!("Setting horizontal scale to 1ms/div...");
    instr.write_string(":HORIzontal:SCALe 1ms").await?;
    let h_scale = instr.query(":HORIzontal:SCALe?").await?;
    println!("New Horizontal Scale: {}/div", h_scale.trim());

    println!("\n--- Channel 1 Settings ---");
    instr.write_string(":CH1:DISPlay ON").await?;
    instr.write_string(":CH1:SCALe 1v").await?;
    instr.write_string(":CH1:COUPling DC").await?;

    let ch1_scale = instr.query(":CH1:SCALe?").await?;
    let ch1_coupling = instr.query(":CH1:COUPling?").await?;
    let ch1_offset = instr.query(":CH1:OFFSet?").await?;
    println!("CH1 Scale: {}/div", ch1_scale.trim());
    println!("CH1 Coupling: {}", ch1_coupling.trim());
    println!("CH1 Offset: {} div", ch1_offset.trim());

    // Edge trigger on CH1, rising, at the centre of the screen. The trigger
    // level is in divisions.
    println!("\n--- Trigger Settings ---");
    instr.write_string(":TRIGger:SINGle:MODE EDGE").await?;
    instr
        .write_string(":TRIGger:SINGle:EDGE:SOURce CH1")
        .await?;
    instr
        .write_string(":TRIGger:SINGle:EDGE:SLOPe RISE")
        .await?;
    instr.write_string(":TRIGger:SINGle:EDGE:LEVel 0").await?;

    let trig_source = instr.query(":TRIGger:SINGle:EDGE:SOURce?").await?;
    let trig_level = instr.query(":TRIGger:SINGle:EDGE:LEVel?").await?;
    let trig_slope = instr.query(":TRIGger:SINGle:EDGE:SLOPe?").await?;
    println!("Trigger Source: {}", trig_source.trim());
    println!("Trigger Level: {} div", trig_level.trim());
    println!("Trigger Slope: {}", trig_slope.trim());

    println!("\n--- Acquisition ---");
    println!("Starting acquisition...");
    instr.write_string(":RUN").await?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let status = instr.query(":TRIGger:STATUS?").await?;
    println!("Trigger status: {}", status.trim());

    // Measurements apply to the channel chosen with :MEASure:SOURce.
    println!("\n--- Measurements (Channel 1) ---");
    instr.write_string(":MEASure:SOURce CH1").await?;
    let measurements = [
        ("FREQuency", "Frequency", "Hz"),
        ("PERiod", "Period", "s"),
        ("VMAX", "Vmax", "V"),
        ("VMIN", "Vmin", "V"),
        ("VPP", "Vpp", "V"),
        ("VAVG", "Vavg", "V"),
        ("VRMS", "Vrms", "V"),
    ];
    for (item, name, unit) in measurements {
        match instr.query(&format!(":MEASure:{item}?")).await {
            Ok(value) => match parse_measurement(&value) {
                Some(v) => println!("{name}: {v:.6e} {unit}"),
                None => println!("{name}: (cannot be measured)"),
            },
            Err(e) => println!("{name}: Error - {e}"),
        }
    }

    // :WAVeform:DATA? returns the displayed channels as one binary packet
    // inside an IEEE 488.2 block: 16-bit samples plus scale information.
    println!("\n--- Waveform Data ---");
    let data = instr.query_block(":WAVeform:DATA?").await?;
    println!("Received a {}-byte packet", data.len());
    match WaveformPacket::parse(&data) {
        Ok(Some(wf)) => {
            println!(
                "Status: {}, resolution: {} bits",
                wf.status_name(),
                wf.resolution
            );
            for trace in &wf.traces {
                print!("CH{}: {} samples", trace.channel + 1, trace.samples.len());
                match wf.volts(trace) {
                    Some(volts) => {
                        let first: Vec<_> =
                            volts.iter().take(10).map(|v| format!("{v:.3}")).collect();
                        println!(", first 10 in volts: {}", first.join(", "));
                    }
                    None => println!(
                        ", first 10 ADC values: {:?}",
                        &trace.samples[..10.min(trace.samples.len())]
                    ),
                }
            }
        }
        Ok(None) => println!("No new waveform data"),
        Err(e) => println!("Could not parse the waveform packet: {e}"),
    }

    println!("\n--- Stopping Acquisition ---");
    instr.write_string(":STOP").await?;
    println!("Acquisition stopped.");

    // Auto-scale (optional - useful for unknown signals). Progress reaches
    // 100 when it is done.
    // instr.write_string(":AUToset").await?;
    // while instr.query(":AUToset:PROGress?").await?.trim() != "100" {
    //     tokio::time::sleep(Duration::from_millis(200)).await;
    // }

    println!("\n=== Example Complete ===");

    Ok(())
}

/// Example: Configure for 1kHz sine wave measurement
#[expect(dead_code, reason = "shown for reference; not called by main")]
async fn configure_for_1khz_sine(instr: &Session) -> rvisa::Result<()> {
    // About 5 cycles at 1 kHz across the 10 divisions.
    instr.write_string(":HORIzontal:SCALe 500us").await?;

    // Channel 1 for a typical 1 Vpp signal.
    instr.write_string(":CH1:SCALe 500mv").await?;
    instr.write_string(":CH1:OFFSet 0").await?;
    instr.write_string(":CH1:COUPling AC").await?;

    // Several commands can share one line, separated by ';'.
    instr
        .write_string(
            ":TRIGger:SINGle:MODE EDGE;:TRIGger:SINGle:EDGE:SOURce CH1;\
             :TRIGger:SINGle:EDGE:SLOPe RISE;:TRIGger:SINGle:EDGE:LEVel 0",
        )
        .await?;

    Ok(())
}
