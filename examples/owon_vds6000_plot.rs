//! Example: OWON VDS6000 Series PC Oscilloscope with TUI Plot
//!
//! This example demonstrates how to acquire waveform data from OWON VDS6000 Series
//! PC Oscilloscopes and display it in a terminal UI graph.
//!
//! # Requirements
//!
//! - OWON VDS6000 Series oscilloscope connected via USB
//! - On Linux, you may need udev rules for USB access without root
//!
//! # Usage
//!
//! ```sh
//! cargo run --example owon_vds6000_plot
//! ```
//!
//! Press 'q' to quit, 'r' to refresh waveform, 'a' for auto-scale.

use crossterm::{
    event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Style, Stylize},
    symbols::Marker,
    text::{Line, Span},
    widgets::{Axis, Block, Borders, Chart, Dataset, GraphType, Paragraph},
    Frame, Terminal,
};
use rvisa::prelude::*;
use std::{
    io::stdout,
    sync::Arc,
    time::Duration,
};

/// OWON USB Vendor ID
const OWON_VID: u16 = 0x5345;

/// Application state
struct App {
    /// Instrument session
    instr: Arc<Session>,
    /// Waveform data points (x, y)
    waveform: Vec<(f64, f64)>,
    /// Time scale (s/div)
    time_scale: f64,
    /// Voltage scale (V/div)
    volt_scale: f64,
    /// Status message
    status: String,
    /// Device identification
    device_id: String,
    /// Current measurements
    measurements: Measurements,
    /// Should quit
    should_quit: bool,
}

#[derive(Default)]
struct Measurements {
    frequency: String,
    vpp: String,
    vmax: String,
    vmin: String,
    vrms: String,
}

impl App {
    async fn new(instr: Arc<Session>) -> rvisa::Result<Self> {
        // Query device ID
        let device_id = instr.query("*IDN?").await.unwrap_or_else(|_| "Unknown".into());

        // Get initial scales
        let time_scale = instr
            .query(":HORIzontal:SCALe?")
            .await
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(1e-3);

        let volt_scale = instr
            .query(":CH1:SCALe?")
            .await
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(1.0);

        let mut app = Self {
            instr,
            waveform: Vec::new(),
            time_scale,
            volt_scale,
            status: "Auto-refresh ON (200ms). Press 'p' to pause.".into(),
            device_id: device_id.trim().to_string(),
            measurements: Measurements::default(),
            should_quit: false,
        };

        // Acquire initial waveform
        app.refresh_waveform().await;

        Ok(app)
    }

    async fn refresh_waveform(&mut self) {
        self.status = "Acquiring waveform...".into();

        // Set waveform source and format
        let _ = self.instr.write(b":WAVeform:SOURce CH1\n").await;
        let _ = self.instr.write(b":WAVeform:FORMat BYTE\n").await;

        // Get scales
        if let Ok(ts) = self.instr.query(":HORIzontal:SCALe?").await {
            self.time_scale = ts.trim().parse().unwrap_or(self.time_scale);
        }
        if let Ok(vs) = self.instr.query(":CH1:SCALe?").await {
            self.volt_scale = vs.trim().parse().unwrap_or(self.volt_scale);
        }

        // Query waveform data as raw bytes (may contain binary data)
        match self.instr.query_bytes(":WAVeform:DATA?", 64 * 1024).await {
            Ok(data) => {
                self.waveform = parse_waveform_bytes(&data, self.time_scale, self.volt_scale);
                self.status = format!(
                    "Acquired {} points. Time: {}/div, Volt: {}/div",
                    self.waveform.len(),
                    format_si(self.time_scale, "s"),
                    format_si(self.volt_scale, "V")
                );
            }
            Err(e) => {
                self.status = format!("Error acquiring waveform: {}", e);
            }
        }

        // Update measurements
        self.refresh_measurements().await;
    }

    async fn refresh_measurements(&mut self) {
        self.measurements.frequency = self
            .instr
            .query(":MEASure:FREQuency? CH1")
            .await
            .map(|s| format_measurement(&s, "Hz"))
            .unwrap_or_else(|_| "---".into());

        self.measurements.vpp = self
            .instr
            .query(":MEASure:VPP? CH1")
            .await
            .map(|s| format_measurement(&s, "V"))
            .unwrap_or_else(|_| "---".into());

        self.measurements.vmax = self
            .instr
            .query(":MEASure:VMAX? CH1")
            .await
            .map(|s| format_measurement(&s, "V"))
            .unwrap_or_else(|_| "---".into());

        self.measurements.vmin = self
            .instr
            .query(":MEASure:VMIN? CH1")
            .await
            .map(|s| format_measurement(&s, "V"))
            .unwrap_or_else(|_| "---".into());

        self.measurements.vrms = self
            .instr
            .query(":MEASure:VRMS? CH1")
            .await
            .map(|s| format_measurement(&s, "V"))
            .unwrap_or_else(|_| "---".into());
    }

    async fn auto_scale(&mut self) {
        self.status = "Running auto-scale...".into();
        let _ = self.instr.write(b":AUTOSet\n").await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        self.refresh_waveform().await;
    }

    async fn run_acquisition(&mut self) {
        let _ = self.instr.write(b":RUN\n").await;
        self.status = "Acquisition running".into();
    }

    async fn stop_acquisition(&mut self) {
        let _ = self.instr.write(b":STOP\n").await;
        self.status = "Acquisition stopped".into();
    }
}

/// Parse waveform bytes from OWON VDS6000.
///
/// The data format is:
/// - TMC header: #N followed by N digits indicating byte count
/// - Binary data: unsigned 8-bit samples (0-255), where 128 is center
fn parse_waveform_bytes(data: &[u8], time_scale: f64, volt_scale: f64) -> Vec<(f64, f64)> {
    if data.is_empty() {
        return Vec::new();
    }

    // Skip TMC header if present: #NXXXXXX
    let samples = if data.first() == Some(&b'#') {
        if let Some(&n_byte) = data.get(1) {
            let n = (n_byte as char).to_digit(10).unwrap_or(0) as usize;
            let header_len = 2 + n;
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

    // Convert bytes to voltage values
    // OWON typically uses 8-bit samples where 128 is the center (0V reference)
    // Full scale is typically 8 divisions
    let center = 128.0;
    let divisions = 8.0;
    let volts_per_count = (volt_scale * divisions) / 256.0;

    // Time axis: 10 divisions total
    let total_time = time_scale * 10.0;
    let n = samples.len().max(1) as f64;

    samples
        .iter()
        .enumerate()
        .map(|(i, &sample)| {
            let x = (i as f64 / n) * total_time - (total_time / 2.0);
            let y = (sample as f64 - center) * volts_per_count;
            (x, y)
        })
        .collect()
}

fn format_si(value: f64, unit: &str) -> String {
    let (scaled, prefix) = if value.abs() >= 1.0 {
        (value, "")
    } else if value.abs() >= 1e-3 {
        (value * 1e3, "m")
    } else if value.abs() >= 1e-6 {
        (value * 1e6, "u")
    } else if value.abs() >= 1e-9 {
        (value * 1e9, "n")
    } else {
        (value * 1e12, "p")
    };
    format!("{:.2} {}{}", scaled, prefix, unit)
}

fn format_measurement(s: &str, unit: &str) -> String {
    s.trim()
        .parse::<f64>()
        .map(|v| format_si(v, unit))
        .unwrap_or_else(|_| s.trim().to_string())
}

fn ui(frame: &mut Frame, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Title
            Constraint::Min(10),   // Chart
            Constraint::Length(5), // Measurements
            Constraint::Length(3), // Status
        ])
        .split(frame.area());

    // Title
    let title = Paragraph::new(Line::from(vec![
        Span::styled("OWON VDS6000 ", Style::default().fg(Color::Cyan).bold()),
        Span::raw(&app.device_id),
    ]))
    .block(Block::default().borders(Borders::ALL).title("Device"));
    frame.render_widget(title, chunks[0]);

    // Chart
    render_chart(frame, app, chunks[1]);

    // Measurements
    render_measurements(frame, app, chunks[2]);

    // Status bar
    let status = Paragraph::new(Line::from(vec![
        Span::styled("[p]", Style::default().fg(Color::Yellow)),
        Span::raw(" Pause  "),
        Span::styled("[a]", Style::default().fg(Color::Yellow)),
        Span::raw(" Auto  "),
        Span::styled("[space]", Style::default().fg(Color::Yellow)),
        Span::raw(" Run/Stop  "),
        Span::styled("[q]", Style::default().fg(Color::Yellow)),
        Span::raw(" Quit  | "),
        Span::styled(&app.status, Style::default().fg(Color::Green)),
    ]))
    .block(Block::default().borders(Borders::ALL));
    frame.render_widget(status, chunks[3]);
}

fn render_chart(frame: &mut Frame, app: &App, area: Rect) {
    if app.waveform.is_empty() {
        let empty = Paragraph::new("No waveform data. Press 'r' to refresh.")
            .block(Block::default().borders(Borders::ALL).title("CH1 Waveform"));
        frame.render_widget(empty, area);
        return;
    }

    // Calculate bounds
    let (x_min, x_max) = app
        .waveform
        .iter()
        .fold((f64::MAX, f64::MIN), |(min, max), (x, _)| {
            (min.min(*x), max.max(*x))
        });

    let (y_min, y_max) = app
        .waveform
        .iter()
        .fold((f64::MAX, f64::MIN), |(min, max), (_, y)| {
            (min.min(*y), max.max(*y))
        });

    // Add some padding to Y bounds
    let y_range = (y_max - y_min).max(0.1);
    let y_min = y_min - y_range * 0.1;
    let y_max = y_max + y_range * 0.1;

    let datasets = vec![Dataset::default()
        .name("CH1")
        .marker(Marker::Braille)
        .graph_type(GraphType::Line)
        .style(Style::default().fg(Color::Yellow))
        .data(&app.waveform)];

    let chart = Chart::new(datasets)
        .block(
            Block::default()
                .title(format!(
                    "CH1 Waveform ({} points)",
                    app.waveform.len()
                ))
                .borders(Borders::ALL),
        )
        .x_axis(
            Axis::default()
                .title("Time")
                .style(Style::default().fg(Color::Gray))
                .bounds([x_min, x_max])
                .labels(vec![
                    Span::raw(format_si(x_min, "s")),
                    Span::raw("0"),
                    Span::raw(format_si(x_max, "s")),
                ]),
        )
        .y_axis(
            Axis::default()
                .title("Voltage")
                .style(Style::default().fg(Color::Gray))
                .bounds([y_min, y_max])
                .labels(vec![
                    Span::raw(format_si(y_min, "V")),
                    Span::raw(format_si((y_min + y_max) / 2.0, "V")),
                    Span::raw(format_si(y_max, "V")),
                ]),
        );

    frame.render_widget(chart, area);
}

fn render_measurements(frame: &mut Frame, app: &App, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(20),
            Constraint::Percentage(20),
            Constraint::Percentage(20),
            Constraint::Percentage(20),
            Constraint::Percentage(20),
        ])
        .split(area);

    let measurements = [
        ("Freq", &app.measurements.frequency, Color::Cyan),
        ("Vpp", &app.measurements.vpp, Color::Yellow),
        ("Vmax", &app.measurements.vmax, Color::Green),
        ("Vmin", &app.measurements.vmin, Color::Red),
        ("Vrms", &app.measurements.vrms, Color::Magenta),
    ];

    for (i, (name, value, color)) in measurements.iter().enumerate() {
        let p = Paragraph::new(Line::from(vec![
            Span::styled(*name, Style::default().fg(*color).bold()),
            Span::raw(": "),
            Span::raw(*value),
        ]))
        .block(Block::default().borders(Borders::ALL));
        frame.render_widget(p, chunks[i]);
    }
}

async fn find_owon_device() -> rvisa::Result<Arc<Session>> {
    let rm = DefaultRM::open().await?;

    // Find USB instruments
    let mut finder = rm.find_resources("USB?*::INSTR").await?;

    while let Some(rsrc) = finder.next().await {
        if let ResourceAddress::Usb(ref usb_addr) = rsrc {
            if usb_addr.manufacturer_id == OWON_VID {
                let resource_string = rsrc.to_resource_string();
                let instr = rm.open_resource(&resource_string).await?;
                instr.set_timeout(5000).await;
                return Ok(instr);
            }
        }
    }

    Err(rvisa::Error::new(rvisa::types::StatusCode::ERROR_RSRC_NFOUND)
        .with_context("No OWON device found"))
}

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    // Find and connect to OWON device
    println!("Searching for OWON VDS6000 Series oscilloscope...");
    let instr = find_owon_device().await?;
    println!("Connected! Starting TUI...");

    // Setup terminal
    enable_raw_mode()?;
    let mut stdout = stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    // Create app
    let mut app = App::new(instr).await?;

    // Auto-refresh interval
    let mut last_refresh = std::time::Instant::now();
    let refresh_interval = Duration::from_millis(200);
    let mut auto_refresh = true;

    // Main loop
    loop {
        terminal.draw(|f| ui(f, &app))?;

        // Auto-refresh waveform
        if auto_refresh && last_refresh.elapsed() >= refresh_interval {
            app.refresh_waveform().await;
            last_refresh = std::time::Instant::now();
        }

        // Poll for events with short timeout
        if event::poll(Duration::from_millis(10))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    match key.code {
                        KeyCode::Char('q') => {
                            app.should_quit = true;
                        }
                        KeyCode::Char('r') => {
                            app.refresh_waveform().await;
                            last_refresh = std::time::Instant::now();
                        }
                        KeyCode::Char('p') => {
                            // Toggle auto-refresh (pause)
                            auto_refresh = !auto_refresh;
                            app.status = if auto_refresh {
                                "Auto-refresh ON".into()
                            } else {
                                "Auto-refresh OFF (paused)".into()
                            };
                        }
                        KeyCode::Char('a') => {
                            app.auto_scale().await;
                        }
                        KeyCode::Char(' ') => {
                            // Toggle run/stop
                            static mut RUNNING: bool = true;
                            unsafe {
                                if RUNNING {
                                    app.stop_acquisition().await;
                                } else {
                                    app.run_acquisition().await;
                                }
                                RUNNING = !RUNNING;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        if app.should_quit {
            break;
        }
    }

    // Restore terminal
    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;

    println!("Goodbye!");
    Ok(())
}
