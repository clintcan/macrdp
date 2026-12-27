//! Give each CGVirtualDisplay a process lifetime. A delayed SCK callback
//! or a retained Rust reference in the server cannot keep its descriptor
//! registered after the owner exits. The private socket is also a crash lease.
use super::private_api;
use anyhow::{anyhow, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

#[cfg(not(test))]
pub(crate) const ARG: &str = "--internal-virtual-display-owner";

#[derive(Serialize, Deserialize)]
enum Request {
    Create {
        width: u32,
        height: u32,
        hz: u32,
        hidpi: bool,
        mm: (f64, f64),
        serial: u32,
        product: Option<u32>,
    },
    Id,
    Resize(u32, u32, u32, bool),
}

type Reply = std::result::Result<u32, String>;

pub(super) struct Owner {
    child: Child,
    channel: UnixStream,
    id: u32,
}

impl Owner {
    pub(super) fn start(
        width: u32,
        height: u32,
        hz: u32,
        hidpi: bool,
        mm: (f64, f64),
        serial: u32,
        product: Option<u32>,
    ) -> Result<Self> {
        let mut owner = Self::spawn()?;
        owner.id = owner.call(Request::Create {
            width,
            height,
            hz,
            hidpi,
            mm,
            serial,
            product,
        })?;
        tracing::info!(
            pid = owner.child.id(),
            display_id = owner.id,
            "virtual display owner started"
        );
        Ok(owner)
    }

    fn spawn() -> Result<Self> {
        let (channel, peer) = UnixStream::pair()?;
        channel.set_read_timeout(Some(Duration::from_secs(5)))?;
        channel.set_write_timeout(Some(Duration::from_millis(500)))?;
        let mut cmd = Command::new(std::env::current_exe()?);
        #[cfg(not(test))]
        cmd.arg(ARG);
        #[cfg(test)]
        cmd.args([
            "--ignored",
            "--exact",
            "virtual_display::owner::owner_entry",
        ])
        .env("MACRDP_TEST_OWNER", "1");
        let child = cmd
            .stdin(Stdio::from(OwnedFd::from(peer)))
            .stdout(Stdio::null())
            .spawn()?;
        drop(cmd);
        Ok(Self {
            child,
            channel,
            id: 0,
        })
    }

    // Serialized by the parent VirtualDisplay mutex. Never accept a late
    // reply as the answer to a different request.
    fn call(&self, request: Request) -> Result<u32> {
        let exchange = || -> Result<Reply> {
            let mut io = &self.channel;
            let mut frame = serde_json::to_vec(&request)?;
            frame.push(b'\n');
            io.write_all(&frame)?;
            let mut line = String::new();
            ensure!(
                BufReader::new(io).read_line(&mut line)? != 0,
                "virtual display owner exited"
            );
            Ok(serde_json::from_str(&line)?)
        };
        match exchange() {
            Ok(reply) => reply.map_err(anyhow::Error::msg),
            Err(e) => {
                let _ = self.channel.shutdown(std::net::Shutdown::Both);
                Err(e)
            }
        }
    }

    pub(super) fn display_id(&self) -> u32 {
        self.id
    }
    pub(super) fn live_display_id(&self) -> u32 {
        self.call(Request::Id).unwrap_or_else(|error| {
            tracing::warn!(%error,"lost virtual display owner");
            0
        })
    }
    pub(super) fn apply_mode(&self, w: u32, h: u32, hz: u32, hidpi: bool) -> Result<()> {
        self.call(Request::Resize(w, h, hz, hidpi)).map(|_| ())
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        let _ = self.channel.shutdown(std::net::Shutdown::Both);
        for _ in 0..50 {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        tracing::warn!(
            display_id = self.id,
            "terminating unresponsive virtual display owner"
        );
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(crate) fn run() -> Result<()> {
    // The parent passes a socket as stdin before any server runtime starts.
    let mut channel = unsafe { UnixStream::from_raw_fd(0) };
    channel.peer_addr().context("missing owner socket")?;
    let mut handle: Option<private_api::Handle> = None;
    for line in BufReader::new(channel.try_clone()?).lines() {
        let request: Request = serde_json::from_str(&line?)?;
        let result = (|| -> Result<u32> {
            match request {
                Request::Create {
                    width,
                    height,
                    hz,
                    hidpi,
                    mm,
                    serial,
                    product,
                } if handle.is_none() => {
                    let display = private_api::create(
                        width, height, hz, "macrdp", hidpi, hidpi, mm, serial, product,
                    )?;
                    let id = display.display_id();
                    handle = Some(display);
                    Ok(id)
                }
                Request::Id => Ok(handle.as_ref().context("no display")?.live_display_id()),
                Request::Resize(w, h, hz, hidpi) => {
                    let display = handle.as_ref().context("no display")?;
                    display.apply_mode(w, h, hz, hidpi)?;
                    Ok(display.live_display_id())
                }
                _ => Err(anyhow!("duplicate create")),
            }
        })();
        let reply: Reply = result.map_err(|e| format!("{e:#}"));
        let mut frame = serde_json::to_vec(&reply)?;
        frame.push(b'\n');
        channel.write_all(&frame)?;
    }
    Ok(())
}

#[cfg(test)]
#[test]
#[ignore = "private child of display tests"]
fn owner_entry() {
    if std::env::var_os("MACRDP_TEST_OWNER").is_some() {
        run().unwrap();
    }
}

#[test]
fn owner_rejects_commands_before_create_and_exits_on_eof() {
    // Exercise the real helper protocol without registering a display.
    let mut owner = Owner::spawn().unwrap();
    let error = owner.call(Request::Id).unwrap_err();
    assert_eq!(error.to_string(), "no display");
    owner.channel.shutdown(std::net::Shutdown::Write).unwrap();
    for _ in 0..100 {
        if let Some(status) = owner.child.try_wait().unwrap() {
            assert!(status.success());
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("display owner did not exit when its parent closed the socket");
}
