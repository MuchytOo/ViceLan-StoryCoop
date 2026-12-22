//! The ViceLAN server as a program of its own, for a PC that does not run the
//! game, or a server that should be up before anyone starts it:
//!
//! ```text
//! vicelan-server                       # port 7777, a lobby with a new code
//! vicelan-server --port 9000 --code K7XQ2M --max 16
//! ```
//!
//! It opens one lobby and keeps it open; every player joins it from the menu
//! (F2 > Join) with this PC's address and the code it prints.  Nobody's game
//! owns the world there: each keeps its own clock, weather and street.  To
//! share those, one player hosts from the game instead (F2 > Host).

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use vicelan::relay;

fn main() {
    let mut port = 7777u16;
    let mut code = String::new();
    let mut max = 16usize;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => port = args.next().and_then(|p| p.parse().ok()).unwrap_or(port),
            "--code" => code = args.next().and_then(|c| vicelan::config::clean_code(&c)).unwrap_or_default(),
            "--max" => max = args.next().and_then(|n| n.parse().ok()).unwrap_or(max),
            "-h" | "--help" => {
                println!("usage: vicelan-server [--port N] [--code ABC123] [--max N]");
                println!("       defaults: port 7777, a new code, 16 players");
                return;
            }
            other => {
                eprintln!("unknown argument {other} (--help lists them)");
                std::process::exit(2);
            }
        }
    }
    if code.is_empty() {
        code = relay::make_code();
    }
    let ip = relay::local_ip().unwrap_or_else(|| "<this PC's IP, see ipconfig>".into());
    println!("ViceLAN server {}", vicelan::VERSION);
    println!();
    println!("  In the game, on every PC: F2 > JOIN");
    println!("    Host address  {ip}:{port}");
    println!("    Lobby code    {code}");
    println!();
    let log: relay::Log = Arc::new(|line: &str| println!("{line}"));
    if let Err(why) = relay::serve_lobby(port, Arc::new(AtomicBool::new(false)), log, &code, max) {
        eprintln!("vicelan-server: {why}");
        std::process::exit(1);
    }
}
