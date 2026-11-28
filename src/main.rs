mod eventkit;
mod models;
mod server;

use anyhow::{bail, Result};
use rmcp::{transport::stdio, ServiceExt};

use crate::server::AppleRemindersServer;

fn parse_args() -> Result<Option<bool>> {
    let mut confirm_delete = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--confirm-delete" => confirm_delete = true,
            "-h" | "--help" => {
                eprintln!(
                    "Usage: apple-reminder-mcp [--confirm-delete]\n\n\
                     Options:\n  \
                     --confirm-delete  Require human-in-the-loop MCP elicitation before deleting reminders or lists\n  \
                     -h, --help        Show this help message"
                );
                return Ok(None);
            }
            other => bail!("Unknown option: {other}. Run with --help for usage."),
        }
    }
    Ok(Some(confirm_delete))
}

#[tokio::main]
async fn main() -> Result<()> {
    let Some(confirm_delete) = parse_args()? else {
        return Ok(());
    };
    let service = AppleRemindersServer::new(confirm_delete)
        .serve(stdio())
        .await?;
    service.waiting().await?;
    Ok(())
}
