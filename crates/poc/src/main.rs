//! `bs-poc`: Milestone 1 two-computer chat.
//!
//! ```text
//! # Computer A (server)                 # Computer B (client)
//! bs-poc listen rfcomm                  bs-poc connect rfcomm:AA:BB:CC:DD:EE:FF
//! bs-poc listen tcp:47801               bs-poc connect tcp:192.168.1.20:47801
//! ```

use bluestream_core::engine::LinkView;
use bluestream_core::ids::DeviceId;
use bluestream_core::message::MessageKind;
use bluestream_core::store::{Direction, Record};
use bluestream_poc::{
    device_id_from, parse_command, run, short_id, Command, Options, Report, Role, HELP,
};
use bluestream_transport::{parse_endpoint, parse_listen};
use clap::{Parser, Subcommand};
use std::io::BufRead;
use std::sync::mpsc::channel;
use std::thread;

#[derive(Parser)]
#[command(name = "bs-poc", about = "bluestream milestone-1 proof of concept")]
struct Cli {
    /// This computer's device id (default: hostname).
    #[arg(long, global = true)]
    device: Option<String>,
    /// Only accept a handshake from this device id.
    #[arg(long, global = true)]
    peer: Option<String>,
    #[command(subcommand)]
    mode: Mode,
}

#[derive(Subcommand)]
enum Mode {
    /// Wait for the other computer: `rfcomm`, `rfcomm:CHANNEL`, `tcp`, `tcp:PORT`, `tcp:ADDR:PORT`.
    Listen { spec: String },
    /// Connect to the other computer: `rfcomm:AA:BB:CC:DD:EE:FF[@CHANNEL]` or `tcp:HOST[:PORT]`.
    Connect { spec: String },
}

fn hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "device".into())
}

fn describe(r: &Record) -> String {
    let kind = match &r.message.kind {
        MessageKind::Response { correlation_id } => {
            format!("reply to {}", short_id(correlation_id))
        }
        k => format!("{:?}", k.message_type()).to_lowercase(),
    };
    let arrow = match r.direction {
        Direction::Inbound => format!("<- {}", r.message.sender),
        Direction::Outbound => "->".to_owned(),
    };
    format!(
        "[{}] {arrow} ({kind}, {:?}): {}",
        short_id(&r.message.id),
        r.status,
        r.message.content.as_str()
    )
}

fn render(report: Report) -> String {
    match report {
        Report::Listening(d) => format!("* listening on {d}"),
        Report::Transport(s) => format!("* {s}"),
        Report::Link(LinkView::Up { peer }) => {
            format!("* connected to {} ({})", peer.id, peer.name)
        }
        Report::Link(LinkView::Handshaking) => "* handshaking…".into(),
        Report::Link(LinkView::Down) => "* disconnected (messages will be queued)".into(),
        Report::Accepted(r) => format!("  queued {}", describe(&r)),
        Report::Incoming(r) => format!("\n>>> {}\n", describe(&r)),
        Report::Status { message_id, status } => {
            format!("  [{}] {status:?}", short_id(&message_id))
        }
        Report::Notice(n) => format!("! {n:?}"),
        Report::Records(rs) if rs.is_empty() => "  (none)".into(),
        Report::Records(rs) => rs.iter().map(describe).collect::<Vec<_>>().join("\n"),
        Report::Error(e) => format!("error: {e}"),
    }
}

fn main() {
    let cli = Cli::parse();
    let role = match &cli.mode {
        Mode::Listen { spec } => parse_listen(spec).map(Role::Listen),
        Mode::Connect { spec } => parse_endpoint(spec).map(Role::Dial),
    };
    let role = role.unwrap_or_else(|e| {
        eprintln!("error: {e}");
        std::process::exit(2)
    });
    let peer = cli
        .peer
        .as_deref()
        .map(DeviceId::parse)
        .transpose()
        .unwrap_or_else(|e| {
            eprintln!("error: --peer: {e}");
            std::process::exit(2)
        });
    let name = hostname();
    let device = device_id_from(cli.device.as_deref().unwrap_or(&name));
    let opts = Options {
        device: device.clone(),
        name,
        peer,
        role,
    };

    let (cmd_tx, cmd_rx) = channel();
    let (rep_tx, rep_rx) = channel();
    thread::spawn(move || rep_rx.into_iter().for_each(|r| println!("{}", render(r))));
    thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            match parse_command(&line) {
                Ok(cmd) => {
                    let quit = cmd == Command::Quit;
                    if cmd_tx.send(cmd).is_err() || quit {
                        return;
                    }
                }
                Err(e) => eprintln!("{e}"),
            }
        }
        // stdin closed (e.g. piped input): keep running until Ctrl+C, but stop reading.
        std::mem::forget(cmd_tx);
    });

    println!("bluestream PoC — device id: {device}\n{HELP}");
    run(opts, cmd_rx, rep_tx);
}
