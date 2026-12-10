//! List the instruments rvisa can find: USB and serial devices, and LAN
//! instruments that answer VXI-11 broadcasts or advertise themselves over
//! mDNS. Each one is opened and asked for `*IDN?`.
//!
//! ```bash
//! cargo run --example list_resources
//! ```

use std::sync::Arc;
use std::time::Duration;

use rvisa::interface::tcpip::TcpIpInterface;
use rvisa::prelude::*;

#[tokio::main]
async fn main() -> rvisa::Result<()> {
    let rm = DefaultRM::open().await?;
    rm.register_interface(Arc::new(
        TcpIpInterface::new().with_discovery(Duration::from_secs(1)),
    ));

    let resources = rm.find_resources("?*::INSTR").await?.collect_all().await;
    if resources.is_empty() {
        println!("No instruments found.");
    }
    for address in resources {
        let name = address.to_resource_string();
        // Serial ports may have nothing attached; don't wait long.
        let options = OpenOptions {
            open_timeout: rvisa::attribute::Timeout::Milliseconds(3000),
            ..Default::default()
        };
        let idn = match rm.open_resource_with(&name, options).await {
            Ok(instr) => {
                instr.set_timeout(1000).await;
                match instr.query("*IDN?").await {
                    Ok(idn) => idn.trim().to_string(),
                    Err(err) => format!("(no answer to *IDN?: {err})"),
                }
            }
            Err(err) => format!("(could not open: {err})"),
        };
        println!("{name}\n    {idn}");
    }
    Ok(())
}
