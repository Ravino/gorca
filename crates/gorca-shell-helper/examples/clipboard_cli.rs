// SPDX-License-Identifier: GPL-3.0-or-later
//! Minimal manual/private-rig probe for the helper v4 clipboard client:
//!   clipboard_cli ADDRESS set  < text   (SetClipboardText, 500 ms deadline)
//!   clipboard_cli ADDRESS get           (GetClipboardText, writes raw text to stdout)
//!   clipboard_cli ADDRESS watch         (prints `ready`, then `event` on ClipboardOwnerChanged)
//! Exit status 0 on success, 1 on a helper/client error, 2 on usage/connect failure.
#![allow(clippy::print_stdout, clippy::print_stderr, clippy::disallowed_methods)]

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use gorca_rt::Deadline;
use gorca_shell_helper::ClipboardClient;

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: clipboard_cli ADDRESS set|get|watch");
        std::process::exit(2);
    }
    let conn = match zbus::connection::Builder::address(args[1].as_str()) {
        Ok(b) => match b.method_timeout(Duration::from_secs(10)).build().await {
            Ok(c) => c,
            Err(e) => {
                eprintln!("connect failed: {e}");
                std::process::exit(2);
            }
        },
        Err(e) => {
            eprintln!("bad address: {e}");
            std::process::exit(2);
        }
    };
    let client = ClipboardClient::new(conn);
    let deadline = Deadline(Instant::now() + Duration::from_millis(500));
    match args[2].as_str() {
        "set" => {
            let mut text = String::new();
            if let Err(e) = std::io::stdin().read_to_string(&mut text) {
                eprintln!("read stdin failed: {e}");
                std::process::exit(2);
            }
            match client.set_text(&text, deadline).await {
                Ok(()) => println!("ok"),
                Err(e) => {
                    eprintln!("err: {e:?}");
                    std::process::exit(1);
                }
            }
        }
        "get" => match client.get_text(deadline).await {
            Ok(text) => {
                let _ = std::io::stdout().write_all(text.as_bytes());
            }
            Err(e) => {
                eprintln!("err: {e:?}");
                std::process::exit(1);
            }
        },
        "watch" => match client.subscribe_owner_changed(deadline).await {
            Ok(mut watch) => {
                println!("ready");
                let _ = std::io::stdout().flush();
                match tokio::time::timeout(Duration::from_secs(5), watch.next()).await {
                    Ok(Some(_)) => println!("event"),
                    Ok(None) => println!("closed"),
                    Err(_) => println!("timeout"),
                }
            }
            Err(e) => {
                eprintln!("err: {e:?}");
                std::process::exit(1);
            }
        },
        _ => {
            eprintln!("usage: clipboard_cli ADDRESS set|get|watch");
            std::process::exit(2);
        }
    }
}
