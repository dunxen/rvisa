//! Helpers for OWON VDS6000 oscilloscopes, shared by the examples.
//!
//! References are to the "VDS6000 Series Programming Manual" v1.0.4.

#![allow(dead_code)]

/// OWON's USB vendor ID.
pub const OWON_VID: u16 = 0x5345;

/// The 1-2-5 sequence that the packet's scale indices count through.
fn one_two_five(index: u16, base: f64) -> f64 {
    let decade = 10f64.powi(i32::from(index / 3));
    let step = [1.0, 2.0, 5.0][usize::from(index % 3)];
    base * decade * step
}

/// Parse a value with an SI suffix and a unit, as the scope reports its
/// scales: `"200us"`, `"1.0ms"`, `"500mv"`, `"1v"`, `"2.000000e-03"`.
pub fn parse_scaled(text: &str, unit: char) -> Option<f64> {
    let s = text.trim().to_ascii_lowercase();
    let s = s.strip_suffix(unit.to_ascii_lowercase()).unwrap_or(&s);
    let (number, factor) = match s.char_indices().last()? {
        (i, 'n') => (&s[..i], 1e-9),
        (i, 'u') => (&s[..i], 1e-6),
        (i, 'm') => (&s[..i], 1e-3),
        (i, 'k') => (&s[..i], 1e3),
        _ => (s, 1.0),
    };
    number.trim().parse::<f64>().ok().map(|n| n * factor)
}

/// A measurement result. The scope answers 9.9e36 when it can't measure.
pub fn parse_measurement(text: &str) -> Option<f64> {
    text.trim().parse::<f64>().ok().filter(|v| v.abs() < 9e36)
}

/// One channel's samples from a `:WAVeform:DATA?` packet.
#[derive(Debug, Clone, PartialEq)]
pub struct Trace {
    /// 0 for CH1 to 3 for CH4.
    pub channel: u16,
    /// Raw 16-bit ADC values; 6400 counts per division.
    pub samples: Vec<i16>,
}

/// The parts of a `:WAVeform:DATA?` packet used here (manual section 7).
/// All multi-byte values are little-endian.
#[derive(Debug, Clone, PartialEq)]
pub struct WaveformPacket {
    /// 0 auto, 1 triggered, 2 stopped, 3 ready, 4 scan, 5 error.
    pub running_status: u16,
    /// Vertical resolution in bits (8, 12 or 14).
    pub resolution: u16,
    /// Traces of the first overlap, one per channel in the packet.
    pub traces: Vec<Trace>,
    /// Volts per division of each channel when the data was acquired.
    pub volts_per_div: [Option<f64>; 4],
    /// Zero position of each channel, in divisions.
    pub zero_div: [Option<f64>; 4],
    /// Seconds per division of the acquisition.
    pub seconds_per_div: Option<f64>,
    /// Seconds between adjacent samples.
    pub sample_interval: Option<f64>,
}

impl WaveformPacket {
    /// Parse the packet (the data of the IEEE 488.2 block, without its
    /// `#9…` header). Returns `Ok(None)` for the empty packet the scope
    /// sends when it has no new data.
    pub fn parse(data: &[u8]) -> Result<Option<Self>, String> {
        let u16_at = |offset: usize| -> Option<u16> {
            Some(u16::from_le_bytes(
                data.get(offset..offset + 2)?.try_into().ok()?,
            ))
        };
        let u32_at = |offset: usize| -> Option<u32> {
            Some(u32::from_le_bytes(
                data.get(offset..offset + 4)?.try_into().ok()?,
            ))
        };
        let f32_at = |offset: usize| -> Option<f64> {
            u32_at(offset).map(|bits| f64::from(f32::from_bits(bits)))
        };
        let short = || format!("packet too short ({} bytes)", data.len());

        // N1: the size of the parameter block, which starts at offset 10.
        let n1 = usize::from(u16_at(10).ok_or_else(short)?);
        let running_status = u16_at(12).ok_or_else(short)?;
        let resolution = u16_at(14).ok_or_else(short)?;
        let channels = u16_at(16).ok_or_else(short)?;
        if channels == 0xFFFF || channels == 0 {
            return Ok(None);
        }
        if channels > 4 {
            return Err(format!("packet claims {channels} channels"));
        }
        let points = u32_at(18).ok_or_else(short)? as usize;

        // The waveform data follows the parameters: for each channel, its
        // number and then `points` 16-bit samples.
        let mut pos = n1 + 12;
        let mut traces = Vec::new();
        for _ in 0..channels {
            let channel = u16_at(pos).ok_or_else(short)?;
            let bytes = data
                .get(pos + 2..pos + 2 + points * 2)
                .ok_or_else(|| format!("packet ends inside channel {channel}'s data"))?;
            let samples = bytes
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]))
                .collect();
            traces.push(Trace { channel, samples });
            pos += 2 + points * 2;
        }

        // The accompanying information sits inside the parameter block,
        // so only read what the block actually contains.
        let param = |offset: usize, len: usize| offset + len <= n1 + 10;
        let mut volts_per_div = [None; 4];
        let mut zero_div = [None; 4];
        for ch in 0..4 {
            let v = 260 + 2 * ch;
            if param(v, 2) {
                volts_per_div[ch] = u16_at(v).map(|i| one_two_five(i, 1e-3));
            }
            let z = 268 + 4 * ch;
            if param(z, 4) {
                zero_div[ch] = f32_at(z);
            }
        }
        let seconds_per_div = param(294, 2)
            .then(|| u16_at(294).map(|i| one_two_five(i, 1e-9)))
            .flatten();
        // Stored in microseconds.
        let sample_interval = param(548, 4)
            .then(|| f32_at(548).map(|us| us * 1e-6))
            .flatten()
            .filter(|s| s.is_finite() && *s > 0.0);

        Ok(Some(Self {
            running_status,
            resolution,
            traces,
            volts_per_div,
            zero_div,
            seconds_per_div,
            sample_interval,
        }))
    }

    /// A trace converted to volts, as the manual describes:
    /// `(ADC / 6400 - zero position) * volts per division`.
    pub fn volts(&self, trace: &Trace) -> Option<Vec<f64>> {
        let ch = usize::from(trace.channel);
        let scale = (*self.volts_per_div.get(ch)?)?;
        let zero = (*self.zero_div.get(ch)?)?;
        Some(
            trace
                .samples
                .iter()
                .map(|&adc| (f64::from(adc) / 6400.0 - zero) * scale)
                .collect(),
        )
    }

    pub fn status_name(&self) -> &'static str {
        match self.running_status {
            0 => "auto",
            1 => "triggered",
            2 => "stopped",
            3 => "ready",
            4 => "scan",
            _ => "error",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a packet with `points` samples per channel and an N1 big
    /// enough to hold the accompanying information.
    fn packet(channels: &[(u16, Vec<i16>)], points: u32) -> Vec<u8> {
        const N1: usize = 790;
        let mut p = vec![0u8; N1 + 12];
        p[..8].copy_from_slice(&[0x50, 0x05, 0x0A, 0x0A, 0x06, 0x06, 0x09, 0x09]);
        p[10..12].copy_from_slice(&(N1 as u16).to_le_bytes());
        p[12..14].copy_from_slice(&2u16.to_le_bytes()); // stopped
        p[14..16].copy_from_slice(&8u16.to_le_bytes());
        p[16..18].copy_from_slice(&(channels.len() as u16).to_le_bytes());
        p[18..22].copy_from_slice(&points.to_le_bytes());
        // CH1 at 500 mV/div (index 8), zero at +1 division; CH2 at 2 V/div.
        p[260..262].copy_from_slice(&8u16.to_le_bytes());
        p[262..264].copy_from_slice(&10u16.to_le_bytes());
        p[268..272].copy_from_slice(&1.0f32.to_le_bytes());
        p[272..276].copy_from_slice(&(-2.0f32).to_le_bytes());
        // 200 us/div (index 16), 0.2 us between samples.
        p[294..296].copy_from_slice(&16u16.to_le_bytes());
        p[548..552].copy_from_slice(&0.2f32.to_le_bytes());
        for (channel, samples) in channels {
            p.extend_from_slice(&channel.to_le_bytes());
            for s in samples {
                p.extend_from_slice(&s.to_le_bytes());
            }
        }
        p
    }

    #[test]
    fn parses_traces_and_scales() {
        let data = packet(&[(0, vec![6400, 0, -3200]), (1, vec![1, 2, 3])], 3);
        let wf = WaveformPacket::parse(&data).unwrap().unwrap();
        assert_eq!(wf.status_name(), "stopped");
        assert_eq!(wf.resolution, 8);
        assert_eq!(wf.traces.len(), 2);
        assert_eq!(
            wf.traces[1],
            Trace {
                channel: 1,
                samples: vec![1, 2, 3]
            }
        );
        assert_eq!(wf.volts_per_div[0], Some(0.5));
        assert_eq!(wf.volts_per_div[1], Some(2.0));
        assert!((wf.seconds_per_div.unwrap() - 200e-6).abs() < 1e-12);
        assert!((wf.sample_interval.unwrap() - 0.2e-6).abs() < 1e-9);

        // (6400/6400 - 1) * 0.5 = 0; (0 - 1) * 0.5; (-0.5 - 1) * 0.5.
        let volts = wf.volts(&wf.traces[0]).unwrap();
        assert_eq!(volts, [0.0, -0.5, -0.75]);
    }

    #[test]
    fn empty_and_broken_packets() {
        let mut empty = packet(&[], 0);
        empty[16..18].copy_from_slice(&0xFFFFu16.to_le_bytes());
        assert_eq!(WaveformPacket::parse(&empty).unwrap(), None);

        let full = packet(&[(0, vec![1, 2, 3, 4])], 4);
        assert!(WaveformPacket::parse(&full[..full.len() - 1]).is_err());
        assert!(WaveformPacket::parse(&full[..20]).is_err());
    }

    #[test]
    fn scale_indices() {
        let volts: Vec<_> = (0..12).map(|i| one_two_five(i, 1e-3)).collect();
        assert!((volts[9] - 1.0).abs() < 1e-12, "index 9 is 1 V");
        assert!((volts[11] - 5.0).abs() < 1e-12);
        assert!(
            (one_two_five(9, 1e-9) - 1e-6).abs() < 1e-18,
            "index 9 is 1 us"
        );
    }

    #[test]
    fn scaled_values() {
        let near = |a: Option<f64>, b: f64| (a.unwrap() - b).abs() < b.abs() * 1e-9;
        assert!(near(parse_scaled("200us", 's'), 200e-6));
        assert!(near(parse_scaled("1.0ms\n", 's'), 1e-3));
        assert!(near(parse_scaled("5.0s", 's'), 5.0));
        assert!(near(parse_scaled("10ns", 's'), 10e-9));
        assert!(near(parse_scaled("500mv", 'v'), 0.5));
        assert!(near(parse_scaled("1v", 'v'), 1.0));
        assert!(near(parse_scaled("2.000000e-03", 's'), 2e-3));
        assert_eq!(parse_scaled("fast", 's'), None);
        assert_eq!(parse_measurement("9.900000e+36"), None);
        assert_eq!(parse_measurement("1.000000e+03\n"), Some(1000.0));
    }
}
