//! macrdp PC/SC **IFD handler** — the user-space reader driver macOS's
//! SmartCardServices (`com.apple.ifdreader.slotd`) loads. It implements the
//! public **IFDHandler v3.0** C ABI and forwards every card operation to the
//! macrdp process over a tiny Unix-socket protocol; macrdp turns those into
//! MS-RDPESC calls to the *client's* real reader. Written from scratch so we
//! don't ship the GPL `vpcd` from vsmartcard.
//!
//! slotd loads this only when a USB device matching the bundle Info.plist's
//! `ifdVendorID`/`ifdProductID` is present (the macOS hotplug-trigger quirk).
//! It then calls the `IFDH*` functions below; we declare ourselves NOT
//! thread-safe (see `IFDHGetCapabilities`) so slotd serializes the calls, and a
//! single global `Mutex` guards the connection + cached ATR.
//!
//! The socket is `~/Library/Application Support/macrdp/scard.sock` in the
//! console user's home, and the handler talks to it only if the server runs as
//! that user (`getpeereid`): whoever answers acts as the card reader for macOS,
//! so another account must not be able to. macrdp in turn serves only root
//! (slotd) or its own user. (It used to be 127.0.0.1:40242, open to every
//! account.)
//!
//! Protocol (handler → macrdp request / macrdp → handler reply):
//!   POWER_ON  (1)            → [status:u8]; if 0: [atr_len:u8][atr…]  (1 = no card)
//!   POWER_OFF (2)            → [status:u8]
//!   TRANSMIT  (3)[send_len:u32][apdu…][recv_len:u32] → [status:u8]; if 0: [resp_len:u32][resp…]
//!   PRESENCE  (4)            → [present:u8]   (1 = card present)
//! (multi-byte lengths are big-endian.) `recv_len` is the caller's recv-buffer
//! size (`*RxLength`), forwarded so the server requests exactly that much from
//! the client's card instead of a fixed cap — needed for extended-length APDU
//! responses. When macrdp isn't listening (no client / no redirected reader)
//! connects fail and we report "no card".

#![allow(non_snake_case)]

use std::io::{Read, Write};
use std::os::raw::c_char;
use std::os::unix::net::UnixStream;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

// ---- IFDHandler v3.0 C types ----
type Dword = u32;
type PUchar = *mut u8;
type PDword = *mut u32;
type ResponseCode = i32;
type Lpstr = *mut c_char;

#[repr(C)]
pub struct ScardIoHeader {
    protocol: Dword,
    length: Dword,
}

// ---- IFDHandler v3.0 result + action codes (from PCSC ifdhandler.h) ----
const IFD_SUCCESS: ResponseCode = 0;
const IFD_ERROR_TAG: ResponseCode = 600;
const IFD_ERROR_POWER_ACTION: ResponseCode = 608;
const IFD_COMMUNICATION_ERROR: ResponseCode = 612;
const IFD_NOT_SUPPORTED: ResponseCode = 614;
const IFD_ICC_PRESENT: ResponseCode = 615;
const IFD_ICC_NOT_PRESENT: ResponseCode = 616;

const IFD_POWER_UP: Dword = 500;
const IFD_POWER_DOWN: Dword = 501;
const IFD_RESET: Dword = 502;

const TAG_IFD_ATR: Dword = 0x0303;
const TAG_IFD_SLOT_THREAD_SAFE: Dword = 0x0FAC;
const TAG_IFD_THREAD_SAFE: Dword = 0x0FAD;
const TAG_IFD_SLOTS_NUMBER: Dword = 0x0FAE;
const TAG_IFD_SIMULTANEOUS_ACCESS: Dword = 0x0FAF;

const MAX_ATR: usize = 33;
const IO_TIMEOUT: Duration = Duration::from_millis(5000);

// ---- protocol opcodes ----
const CMD_POWER_ON: u8 = 1;
const CMD_POWER_OFF: u8 = 2;
const CMD_TRANSMIT: u8 = 3;
const CMD_PRESENCE: u8 = 4;
/// (bridge protocol 3) Reset the card on the client and power it on again.
const CMD_RESET: u8 = 5;

/// The bridge command for an `IFDHPowerICC` action that powers the card on:
/// a reset must reach the client's card as a reset, so a verified PIN or a
/// selected applet doesn't outlive it. `None` for the other actions.
fn power_on_command(action: Dword) -> Option<u8> {
    match action {
        IFD_POWER_UP => Some(CMD_POWER_ON),
        IFD_RESET => Some(CMD_RESET),
        _ => None,
    }
}

/// The bridge's socket, under the console user's home — must match
/// `src/rdpdr/smartcard.rs` in macrdp.
const SOCKET: &str = "Library/Application Support/macrdp/scard.sock";

/// The console user, or `None` at the login window. macrdp runs in that
/// user's session.
fn console_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    let owner = if cfg!(feature = "test-skip-dev-console") {
        None
    } else {
        std::fs::metadata("/dev/console").ok().map(|m| m.uid())
    };
    pick_console_uid(owner, system_console_user)
}

/// Up to macOS 26 /dev/console belongs to the console user. On macOS 27 it
/// stays root-owned with a user logged in (#456), so then `system` is asked:
/// it names the user at the screen (with fast user switching too), or
/// "loginwindow". Anything else, a failed call included, is `None`.
fn pick_console_uid(
    dev_console_owner: Option<u32>,
    system: impl FnOnce() -> Option<(String, u32)>,
) -> Option<u32> {
    if let Some(uid) = dev_console_owner.filter(|&uid| uid != 0) {
        return Some(uid);
    }
    let (name, uid) = system()?;
    (name != "loginwindow" && uid != 0).then_some(uid)
}

/// `SCDynamicStoreCopyConsoleUser`: the console user's name and uid.
fn system_console_user() -> Option<(String, u32)> {
    use std::ffi::{c_char, c_void};
    type CFStringRef = *const c_void;
    #[link(name = "SystemConfiguration", kind = "framework")]
    extern "C" {
        fn SCDynamicStoreCopyConsoleUser(
            store: *const c_void,
            uid: *mut u32,
            gid: *mut u32,
        ) -> CFStringRef;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringGetCString(s: CFStringRef, buf: *mut c_char, len: isize, encoding: u32) -> u8;
        fn CFRelease(cf: *const c_void);
    }
    const UTF8: u32 = 0x0800_0100; // kCFStringEncodingUTF8
    let mut uid = 0u32;
    // SAFETY: a null store means the default one; `uid` is a valid out-pointer
    // and the gid is not wanted.
    let name =
        unsafe { SCDynamicStoreCopyConsoleUser(std::ptr::null(), &mut uid, std::ptr::null_mut()) };
    if name.is_null() {
        return None;
    }
    let mut buf = [0 as c_char; 256];
    // SAFETY: `name` is a CFString we own, `buf` is writable for its length.
    let ok = unsafe { CFStringGetCString(name, buf.as_mut_ptr(), buf.len() as isize, UTF8) } != 0;
    // SAFETY: released once, after its last use.
    unsafe { CFRelease(name) };
    // SAFETY: on success `buf` holds a NUL-terminated string.
    let name = ok.then(|| {
        unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    })?;
    Some((name, uid))
}

/// `uid`'s home directory.
fn home_of(uid: u32) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 4096];
    let mut out: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: every pointer is valid for the call; `out` is null on failure.
    let rc = unsafe { libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr(), buf.len(), &mut out) };
    if rc != 0 || out.is_null() || pw.pw_dir.is_null() {
        return None;
    }
    // SAFETY: pw_dir points into `buf`, NUL-terminated.
    let dir = unsafe { std::ffi::CStr::from_ptr(pw.pw_dir) };
    Some(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(
        dir.to_bytes(),
    )))
}

/// The user at the other end of a connected Unix socket.
fn peer_uid(s: &UnixStream) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: a connected socket and two valid out-pointers.
    (unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) } == 0).then_some(uid)
}

/// Connect to the bridge of the console user's macrdp, refusing a socket served
/// by anyone else: whoever answers acts as the card reader for macOS.
fn connect_bridge() -> Option<UnixStream> {
    let uid = console_uid()?;
    let stream = UnixStream::connect(home_of(uid)?.join(SOCKET)).ok()?;
    (peer_uid(&stream) == Some(uid)).then_some(stream)
}

#[derive(Default)]
struct State {
    stream: Option<UnixStream>,
    atr: Vec<u8>,
}

fn state() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(State::default()))
}

impl State {
    /// Ensure a live connection to macrdp, dialing on demand. Returns the stream
    /// or `None` if macrdp isn't listening (no client / no redirected reader).
    fn conn(&mut self) -> Option<&mut UnixStream> {
        if self.stream.is_none() {
            let s = connect_bridge()?;
            let _ = s.set_read_timeout(Some(IO_TIMEOUT));
            let _ = s.set_write_timeout(Some(IO_TIMEOUT));
            self.stream = Some(s);
        }
        self.stream.as_mut()
    }

    /// Drop the connection so the next op redials (after any I/O error).
    fn reset(&mut self) {
        self.stream = None;
        self.atr.clear();
    }
}

/// Run `f` with a live connection; on any I/O error, reset and yield `Err(())`.
fn with_conn<T>(
    s: &mut State,
    f: impl FnOnce(&mut UnixStream) -> std::io::Result<T>,
) -> Result<T, ()> {
    let Some(stream) = s.conn() else {
        return Err(());
    };
    match f(stream) {
        Ok(v) => Ok(v),
        Err(_) => {
            s.reset();
            Err(())
        }
    }
}

fn read_u8(s: &mut UnixStream) -> std::io::Result<u8> {
    let mut b = [0u8; 1];
    s.read_exact(&mut b)?;
    Ok(b[0])
}

fn read_u32(s: &mut UnixStream) -> std::io::Result<u32> {
    let mut b = [0u8; 4];
    s.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}

fn read_vec(s: &mut impl Read, len: usize) -> std::io::Result<Vec<u8>> {
    let mut v = vec![0u8; len];
    s.read_exact(&mut v)?;
    Ok(v)
}

/// The largest response APDU: 65,536 data bytes plus the two status bytes.
const MAX_RESPONSE: usize = 65_538;

/// Read a `len`-byte response the peer announced, refusing (before allocating)
/// one longer than `max` or [`MAX_RESPONSE`]: a peer's length is not trusted
/// before it's checked.
fn read_response(s: &mut impl Read, len: usize, max: usize) -> std::io::Result<Vec<u8>> {
    if len > max.min(MAX_RESPONSE) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "response longer than the receive buffer",
        ));
    }
    read_vec(s, len)
}

// ---- IFDHandler v3.0 entry points ----

/// Open the reader (called when slotd matches the trigger device). We connect
/// lazily per op, so just clear stale state.
#[no_mangle]
pub extern "C" fn IFDHCreateChannelByName(_Lun: Dword, _DeviceName: Lpstr) -> ResponseCode {
    state().lock().unwrap().reset();
    IFD_SUCCESS
}

#[no_mangle]
pub extern "C" fn IFDHCreateChannel(_Lun: Dword, _Channel: Dword) -> ResponseCode {
    state().lock().unwrap().reset();
    IFD_SUCCESS
}

#[no_mangle]
pub extern "C" fn IFDHCloseChannel(_Lun: Dword) -> ResponseCode {
    let mut s = state().lock().unwrap();
    // Best-effort power-off, then drop the connection.
    let _ = with_conn(&mut s, |c| {
        c.write_all(&[CMD_POWER_OFF]).and_then(|_| read_u8(c))
    });
    s.reset();
    IFD_SUCCESS
}

/// Report fixed capabilities. The buffer at `Value` has capacity `*Length` on
/// input; we write the value and set `*Length` to its real size.
#[no_mangle]
pub extern "C" fn IFDHGetCapabilities(
    _Lun: Dword,
    Tag: Dword,
    Length: PDword,
    Value: PUchar,
) -> ResponseCode {
    if Length.is_null() {
        return IFD_COMMUNICATION_ERROR;
    }
    let cap = unsafe { *Length } as usize;
    let write_bytes = |bytes: &[u8]| -> bool {
        if Value.is_null() || cap < bytes.len() {
            return false;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), Value, bytes.len());
            *Length = bytes.len() as u32;
        }
        true
    };
    match Tag {
        TAG_IFD_SLOTS_NUMBER | TAG_IFD_SIMULTANEOUS_ACCESS => {
            if write_bytes(&[1u8]) {
                IFD_SUCCESS
            } else {
                IFD_ERROR_TAG
            }
        }
        TAG_IFD_THREAD_SAFE | TAG_IFD_SLOT_THREAD_SAFE => {
            if write_bytes(&[0u8]) {
                IFD_SUCCESS
            } else {
                IFD_ERROR_TAG
            }
        }
        TAG_IFD_ATR => {
            let atr = state().lock().unwrap().atr.clone();
            if write_bytes(&atr) {
                IFD_SUCCESS
            } else {
                IFD_ERROR_TAG
            }
        }
        _ => IFD_ERROR_TAG,
    }
}

#[no_mangle]
pub extern "C" fn IFDHSetCapabilities(
    _Lun: Dword,
    _Tag: Dword,
    _Length: Dword,
    _Value: PUchar,
) -> ResponseCode {
    // We hold no settable capabilities; accept as a no-op.
    IFD_SUCCESS
}

#[no_mangle]
pub extern "C" fn IFDHSetProtocolParameters(
    _Lun: Dword,
    _Protocol: Dword,
    _Flags: u8,
    _PTS1: u8,
    _PTS2: u8,
    _PTS3: u8,
) -> ResponseCode {
    // The client's real reader negotiates the protocol; accept whatever slotd asks.
    IFD_SUCCESS
}

/// Power up / reset → fetch the card's ATR; power down → release it.
#[no_mangle]
pub extern "C" fn IFDHPowerICC(
    _Lun: Dword,
    Action: Dword,
    Atr: PUchar,
    AtrLength: PDword,
) -> ResponseCode {
    let mut s = state().lock().unwrap();
    match Action {
        IFD_POWER_UP | IFD_RESET => {
            let Some(command) = power_on_command(Action) else {
                return IFD_NOT_SUPPORTED;
            };
            let result = with_conn(&mut s, |c| {
                c.write_all(&[command])?;
                let status = read_u8(c)?;
                if status != 0 {
                    return Ok(None); // no card
                }
                let len = read_u8(c)? as usize;
                Ok(Some(read_vec(c, len)?))
            });
            match result {
                Ok(Some(atr)) if !atr.is_empty() && atr.len() <= MAX_ATR => {
                    s.atr = atr.clone();
                    if Atr.is_null() || AtrLength.is_null() {
                        return IFD_COMMUNICATION_ERROR;
                    }
                    // Per the IFDHandler v3.0 contract the `Atr` buffer is always
                    // MAX_ATR_SIZE (33) and `*AtrLength` is OUTPUT-only — macOS
                    // slotd passes it in as 0, so we must NOT treat it as an input
                    // capacity bound. We already guard atr.len() <= MAX_ATR above.
                    unsafe {
                        std::ptr::copy_nonoverlapping(atr.as_ptr(), Atr, atr.len());
                        *AtrLength = atr.len() as u32;
                    }
                    IFD_SUCCESS
                }
                _ => {
                    s.atr.clear();
                    if !AtrLength.is_null() {
                        unsafe { *AtrLength = 0 };
                    }
                    IFD_ERROR_POWER_ACTION
                }
            }
        }
        IFD_POWER_DOWN => {
            let _ = with_conn(&mut s, |c| {
                c.write_all(&[CMD_POWER_OFF]).and_then(|_| read_u8(c))
            });
            s.atr.clear();
            if !AtrLength.is_null() {
                unsafe { *AtrLength = 0 };
            }
            IFD_SUCCESS
        }
        _ => IFD_NOT_SUPPORTED,
    }
}

/// Forward one command APDU to the client's card and return its response.
#[no_mangle]
pub extern "C" fn IFDHTransmitToICC(
    _Lun: Dword,
    _SendPci: ScardIoHeader,
    TxBuffer: PUchar,
    TxLength: Dword,
    RxBuffer: PUchar,
    RxLength: PDword,
    RecvPci: *mut ScardIoHeader,
) -> ResponseCode {
    if RxLength.is_null() {
        return IFD_COMMUNICATION_ERROR;
    }
    // Caller's recv-buffer capacity; forwarded so the server requests exactly
    // this much from the card (extended responses need more than a fixed cap).
    let recv_cap: u32 = unsafe { *RxLength };
    let cap = recv_cap as usize;
    let apdu: Vec<u8> = if TxLength == 0 || TxBuffer.is_null() {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(TxBuffer, TxLength as usize).to_vec() }
    };

    let mut s = state().lock().unwrap();
    let result = with_conn(&mut s, |c| {
        let mut req = Vec::with_capacity(9 + apdu.len());
        req.push(CMD_TRANSMIT);
        req.extend_from_slice(&(apdu.len() as u32).to_be_bytes()); // send_len
        req.extend_from_slice(&apdu);
        req.extend_from_slice(&recv_cap.to_be_bytes()); // recv_len
        c.write_all(&req)?;
        let status = read_u8(c)?;
        if status != 0 {
            return Ok(None);
        }
        let len = read_u32(c)? as usize;
        Ok(Some(read_response(c, len, cap)?))
    });

    match result {
        Ok(Some(resp)) => {
            if RxBuffer.is_null() || cap < resp.len() {
                return IFD_COMMUNICATION_ERROR;
            }
            unsafe {
                std::ptr::copy_nonoverlapping(resp.as_ptr(), RxBuffer, resp.len());
                *RxLength = resp.len() as u32;
                if !RecvPci.is_null() {
                    (*RecvPci).protocol = _SendPci.protocol;
                }
            }
            IFD_SUCCESS
        }
        _ => IFD_COMMUNICATION_ERROR,
    }
}

#[no_mangle]
pub extern "C" fn IFDHControl(
    _Lun: Dword,
    _dwControlCode: Dword,
    _TxBuffer: PUchar,
    _TxLength: Dword,
    _RxBuffer: PUchar,
    _RxLength: Dword,
    pdwBytesReturned: PDword,
) -> ResponseCode {
    if !pdwBytesReturned.is_null() {
        unsafe { *pdwBytesReturned = 0 };
    }
    IFD_NOT_SUPPORTED
}

/// Is a card present? Polled frequently by slotd.
#[no_mangle]
pub extern "C" fn IFDHICCPresence(_Lun: Dword) -> ResponseCode {
    let mut s = state().lock().unwrap();
    let present = with_conn(&mut s, |c| {
        c.write_all(&[CMD_PRESENCE])?;
        read_u8(c)
    });
    match present {
        Ok(1) => IFD_ICC_PRESENT,
        Ok(_) => IFD_ICC_NOT_PRESENT,
        Err(()) => IFD_ICC_NOT_PRESENT, // macrdp not listening → no card
    }
}

#[cfg(test)]
mod tests {
    use super::pick_console_uid;

    #[test]
    fn the_console_user_comes_from_dev_console_then_from_the_system() {
        let never = || -> Option<(String, u32)> { panic!("asked the system") };
        // Up to macOS 26: the owner of /dev/console, without asking.
        assert_eq!(pick_console_uid(Some(501), never), Some(501));
        // macOS 27: /dev/console is root's, so the system names the user.
        assert_eq!(
            pick_console_uid(Some(0), || Some(("user".into(), 501))),
            Some(501)
        );
        assert_eq!(
            pick_console_uid(None, || Some(("user".into(), 502))),
            Some(502)
        );
        // At the login window, or when the call fails: nobody.
        assert_eq!(
            pick_console_uid(Some(0), || Some(("loginwindow".into(), 0))),
            None
        );
        assert_eq!(
            pick_console_uid(Some(0), || Some(("loginwindow".into(), 501))),
            None
        );
        assert_eq!(pick_console_uid(Some(0), || None), None);
        assert_eq!(pick_console_uid(None, || Some(("root".into(), 0))), None);
    }

    use super::*;

    /// A reset reaches the client's card as a reset (bridge protocol 3), not
    /// as a power-on that would keep a verified PIN.
    #[test]
    fn a_reset_is_sent_as_a_reset() {
        assert_eq!(power_on_command(IFD_POWER_UP), Some(CMD_POWER_ON));
        assert_eq!(power_on_command(IFD_RESET), Some(CMD_RESET));
        assert_eq!(power_on_command(IFD_POWER_DOWN), None);
    }

    #[test]
    fn a_socket_pairs_peer_is_this_user() {
        let (a, _b) = UnixStream::pair().unwrap();
        // SAFETY: getuid has no preconditions.
        assert_eq!(peer_uid(&a), Some(unsafe { libc::getuid() }));
    }

    #[test]
    fn home_of_finds_this_users_home() {
        // SAFETY: getuid has no preconditions.
        let me = unsafe { libc::getuid() };
        let home = home_of(me).expect("a home directory");
        assert_eq!(Some(home.as_os_str()), std::env::var_os("HOME").as_deref());
    }

    #[test]
    fn a_response_longer_than_the_buffer_is_refused_unread() {
        let mut src: &[u8] = &[1, 2, 3, 4];
        assert_eq!(read_response(&mut src, 4, 4).unwrap(), vec![1, 2, 3, 4]);
        let mut src: &[u8] = &[1, 2, 3, 4];
        assert!(read_response(&mut src, 4, 3).is_err());
        assert_eq!(src.len(), 4, "nothing was read");
        // A huge announced length fails before any allocation, whatever the buffer.
        let mut src: &[u8] = &[];
        let err = read_response(&mut src, u32::MAX as usize, usize::MAX).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        let mut src: &[u8] = &[];
        assert!(read_response(&mut src, MAX_RESPONSE + 1, usize::MAX).is_err());
    }
}
