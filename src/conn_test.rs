//! In-process RDP connect/negotiation integration test (Layer 2 "deep").
//!
//! Drives a real IronRDP *client* (`ironrdp-connector` + `ironrdp-tokio`)
//! through the full connect handshake against our own `ironrdp_server::RdpServer`
//! over an in-memory `tokio::io::duplex` pipe — no TCP, no ScreenCaptureKit, no
//! TCC. This is the first protocol-level test that exercises the real acceptor +
//! capability/connection-finalization sequence end to end, rather than a pure
//! decision function in isolation.
//!
//! Security is **TLS-only**: the IronRDP client refuses standard RDP security
//! (`standard RDP security is not supported`), so TLS is mandatory — but CredSSP
//! / NLA is left off (`enable_credssp: false`) so none of the SSPI/NTLM
//! machinery runs and the `NetworkClient` is never called.
//!
//! Display + input are test doubles (not macrdp's `CaptureDisplay`/
//! `MacInputHandler`), so the test is fully cross-platform — it runs on Linux CI
//! AND locally on macOS without touching the screen-capture backend.
//!
//! What it asserts: with `with_honor_client_desktop_size(Some(..))`, a client that
//! requests 1920×1080 gets a session negotiated at 1920×1080 even though the
//! server's display starts at 1024×768 — i.e. the acceptor's
//! client-resolution auto-adopt works across a real handshake. With it off, the
//! client gets the server's own size. (Pure-fn coverage of the adopt decision
//! lives in `capture.rs::adopt_client_size`; this proves the wire path.)

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use anyhow::Result;
use ironrdp_connector::sspi::generator::NetworkRequest;
use ironrdp_connector::{ClientConnector, Config, ConnectorResult, Credentials, DesktopSize};
use ironrdp_pdu::rdp::capability_sets::{BitmapCodecs, Codec, CodecProperty, NsCodec};
use ironrdp_server::{
    ConnectionHandler, ConnectionPolicy, DesktopSize as ServerDesktopSize, DisplayUpdate,
    KeyboardEvent, MouseEvent, RdpServer, RdpServerDisplay, RdpServerDisplayUpdates,
    RdpServerInputHandler, ServerAutoReconnect,
};
use ironrdp_tokio::TokioFramed;
use tokio_rustls::{rustls, TlsConnector};

// ---- server-side test doubles ---------------------------------------------

struct TestInput;
impl RdpServerInputHandler for TestInput {
    fn keyboard(&mut self, _e: KeyboardEvent) {}
    fn mouse(&mut self, _e: MouseEvent) {}
}

/// Yields nothing — the test only needs the connect/negotiation phase, which
/// completes before any frame is required. The server task is cancelled when the
/// test returns, so parking here forever is fine.
struct TestUpdates;
#[async_trait::async_trait]
impl RdpServerDisplayUpdates for TestUpdates {
    async fn next_update(&mut self) -> ironrdp_server::ServerResult<Option<DisplayUpdate>> {
        std::future::pending::<()>().await;
        Ok(None)
    }
}

struct TestDisplay {
    size: ServerDesktopSize,
}
#[async_trait::async_trait]
impl RdpServerDisplay for TestDisplay {
    async fn size(&mut self) -> ServerDesktopSize {
        self.size
    }
    async fn updates(
        &mut self,
        _ctx: ironrdp_server::DisplayContext,
    ) -> ironrdp_server::ServerResult<Box<dyn RdpServerDisplayUpdates>> {
        Ok(Box::new(TestUpdates))
    }
}

/// A do-nothing sound factory for the tests that need a live session, as in
/// production (which always has a sound factory). It holds the `audio_sender`
/// and never sends. Before the 79e763a0 pin a closed audio channel ended the
/// client loop, so this was what kept those sessions up; the server now keeps a
/// session whose audio channel is closed or absent.
struct KeepAliveSound {
    audio_sender: Option<tokio::sync::mpsc::Sender<ironrdp_server::AudioWave>>,
}
impl ironrdp_server::ServerEventSender for KeepAliveSound {
    fn set_sender(
        &mut self,
        _sender: tokio::sync::mpsc::UnboundedSender<ironrdp_server::ServerEvent>,
    ) {
    }
}
impl ironrdp_server::SoundServerFactory for KeepAliveSound {
    fn build_backend(&self) -> Box<dyn ironrdp_server::RdpsndServerHandler> {
        #[derive(Debug)]
        struct NoAudio;
        impl ironrdp_server::RdpsndServerHandler for NoAudio {
            fn get_formats(&self) -> &[ironrdp_rdpsnd::pdu::AudioFormat] {
                &[]
            }
            fn choose_format<'a>(
                &mut self,
                _common: &'a [ironrdp_rdpsnd::server::NegotiatedFormat],
            ) -> Option<&'a ironrdp_rdpsnd::server::NegotiatedFormat> {
                // No server formats (get_formats is empty), so the crate never
                // negotiates audio and never calls this — decline explicitly.
                None
            }
            fn start(
                &mut self,
                _format: &ironrdp_rdpsnd::server::NegotiatedFormat,
            ) -> Result<(), Box<dyn ironrdp_rdpsnd::server::RdpsndError>> {
                Ok(())
            }
            fn stop(&mut self) {}
        }
        Box::new(NoAudio)
    }
    fn set_audio_sender(
        &mut self,
        audio_sender: tokio::sync::mpsc::Sender<ironrdp_server::AudioWave>,
    ) {
        // Hold it so the receiver stays open (never sends).
        self.audio_sender = Some(audio_sender);
    }
}

// ---- client-side plumbing --------------------------------------------------

/// CredSSP is disabled, so the connector never performs a network request and
/// this is never called.
struct NoNetwork;
impl ironrdp_tokio::NetworkClient for NoNetwork {
    async fn send(&mut self, _req: &NetworkRequest) -> ConnectorResult<Vec<u8>> {
        unreachable!("CredSSP disabled — NetworkClient must not be called")
    }
}

/// Accept any server certificate: both ends are in-process and the cert is a
/// throwaway self-signed one generated per test. (Standard test-only verifier.)
#[derive(Debug)]
struct NoCertVerify;
impl rustls::client::danger::ServerCertVerifier for NoCertVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> std::result::Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        use rustls::SignatureScheme::*;
        vec![
            RSA_PKCS1_SHA256,
            RSA_PKCS1_SHA384,
            RSA_PKCS1_SHA512,
            ECDSA_NISTP256_SHA256,
            ECDSA_NISTP384_SHA384,
            RSA_PSS_SHA256,
            RSA_PSS_SHA384,
            RSA_PSS_SHA512,
            ED25519,
        ]
    }
}

// ---- harness ---------------------------------------------------------------

/// Build a server-side `TlsAcceptor` from a fresh throwaway self-signed cert
/// (same `rcgen` path as `main.rs::make_tls_acceptor`, minus the on-disk
/// persistence we don't want in a test).
fn server_tls_acceptor() -> tokio_rustls::TlsAcceptor {
    use rcgen::{generate_simple_self_signed, CertifiedKey};
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};

    let CertifiedKey { cert, key_pair } =
        generate_simple_self_signed(vec!["localhost".to_owned()]).expect("gen self-signed cert");
    let cert_der = CertificateDer::from(cert.der().to_vec());
    let key_der = PrivateKeyDer::try_from(key_pair.serialize_der()).expect("key der");
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .expect("server config");
    tokio_rustls::TlsAcceptor::from(Arc::new(config))
}

/// A minimal client `Config` requesting a `width`×`height` desktop, TLS-only
/// (no CredSSP). Field set mirrors IronRDP's own `examples/screenshot.rs` for
/// this pinned rev.
fn client_config(width: u16, height: u16) -> Config {
    use ironrdp_pdu::gcc::{ConnectionType, KeyboardType};
    use ironrdp_pdu::rdp::capability_sets::MajorPlatformType;
    use ironrdp_pdu::rdp::client_info::{PerformanceFlags, TimezoneInfo};

    Config {
        credentials: Credentials::UsernamePassword {
            username: "test".to_owned(),
            password: "test".to_owned(),
        },
        domain: None,
        enable_tls: true,
        enable_credssp: false,
        // Added to connector Config in the a5d1c682 pin bump; Lan is the canonical
        // default (client config / testsuite / web all use it).
        connection_type: ConnectionType::Lan,
        keyboard_type: KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        keyboard_layout: 0,
        keyboard_functional_keys_count: 12,
        ime_file_name: String::new(),
        dig_product_id: String::new(),
        desktop_size: DesktopSize { width, height },
        bitmap: None,
        client_build: 0,
        client_name: "macrdp-conn-test".to_owned(),
        client_dir: String::new(),
        platform: MajorPlatformType::UNIX,
        enable_server_pointer: false,
        request_data: None,
        autologon: false,
        // Superseded by `audio_playback_mode`, but the struct literal still needs it.
        #[allow(deprecated)]
        enable_audio_playback: false,
        audio_playback_mode: Some(ironrdp_connector::AudioPlaybackMode::Disabled),
        compression_type: None,
        pointer_software_rendering: false,
        multitransport_flags: None,
        performance_flags: PerformanceFlags::default(),
        desktop_scale_factor: 0,
        hardware_id: None,
        license_cache: None,
        timezone_info: TimezoneInfo::default(),
        alternate_shell: String::new(),
        work_dir: String::new(),
        // Added to connector Config by the e258f6a0 pin bump; values as upstream's
        // own e2e tests use, except no RAIL (this client doesn't use it).
        monitor_layout: None,
        enable_standard_rdp_security: false,
        enable_audio_capture: false,
        support_dyn_vc_gfx_protocol: false,
        remote_application_mode: false,
        rail_support_level: ironrdp_pdu::rdp::capability_sets::RailSupportLevel::empty(),
        // Added to connector Config by the 79e763a0 pin bump. V5_PLUS is what the
        // connector sent before it let the client choose.
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        monitor_extended_layout: None,
        relative_mouse_input: false,
        rdp_version: ironrdp_pdu::gcc::RdpVersion::V5_PLUS,
    }
}

/// Reads from `framed` for `window` and returns `Ok(())` when the connection
/// stays open, or the read result that ended it. The server may still send
/// PDUs (for example the logon notification at activation), so a PDU does not
/// count as the end of the session; only an error or EOF does.
async fn stays_open<S>(
    framed: &mut TokioFramed<S>,
    window: std::time::Duration,
) -> std::result::Result<(), std::io::Error>
where
    S: tokio::io::AsyncRead + Unpin + Send + Sync,
{
    let deadline = tokio::time::Instant::now() + window;
    loop {
        match tokio::time::timeout_at(deadline, framed.read_pdu()).await {
            Err(_elapsed) => return Ok(()),
            Ok(Ok(_pdu)) => continue,
            Ok(Err(e)) => return Err(e),
        }
    }
}

/// Best-effort tracing init so `RUST_LOG` surfaces server/connector logs under
/// `--nocapture`. Idempotent (`try_init`).
fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_test_writer()
        .try_init();
}

/// Build a fresh test server (TLS, test-double display/input, the given bitmap
/// `codecs`) whose display is fixed at `server_w`×`server_h`. The returned
/// server can serve **many** sequential connections via `run_connection` — that
/// reuse is what the reconnect soak test exercises.
fn build_test_server(
    server_w: u16,
    server_h: u16,
    honor: bool,
    max: Option<(u16, u16)>,
    codecs: BitmapCodecs,
) -> RdpServer {
    build_test_server_on(3389, server_w, server_h, honor, max, codecs)
}

/// As [`build_test_server`], but bound to `port` — only meaningful for a test
/// that drives the real TCP accept loop (`RdpServer::run`) rather than calling
/// `run_connection` over an in-memory duplex.
fn build_test_server_on(
    port: u16,
    server_w: u16,
    server_h: u16,
    honor: bool,
    max: Option<(u16, u16)>,
    codecs: BitmapCodecs,
) -> RdpServer {
    build_test_server_full(port, server_w, server_h, honor, max, codecs, false)
}

/// As above, with `keep_alive` opting into a `KeepAliveSound` factory so a
/// served connection has a sound factory, as in production (the preemption
/// test needs a live session to take over). The negotiate-and-drop tests
/// do not need one.
fn build_test_server_full(
    port: u16,
    server_w: u16,
    server_h: u16,
    honor: bool,
    max: Option<(u16, u16)>,
    codecs: BitmapCodecs,
    keep_alive: bool,
) -> RdpServer {
    let display = TestDisplay {
        size: ServerDesktopSize {
            width: server_w,
            height: server_h,
        },
    };
    let sound: Option<Box<dyn ironrdp_server::SoundServerFactory>> = if keep_alive {
        Some(Box::new(KeepAliveSound { audio_sender: None }))
    } else {
        None
    };
    RdpServer::builder()
        .with_addr((Ipv4Addr::LOCALHOST, port))
        .with_tls(server_tls_acceptor())
        .with_input_handler(TestInput)
        .with_display_handler(display)
        .with_sound_factory(sound)
        .with_bitmap_codecs(codecs)
        .with_honor_client_desktop_size(honor_client_size(honor, max))
        .with_connection_policy(ConnectionPolicy::Preempt)
        .build()
}

/// The honored-size setting as `main.rs` builds it: the operator ceiling, or
/// MS-RDPBCGR's own 8192 maximum, when auto-adopt is on.
fn honor_client_size(honor: bool, max: Option<(u16, u16)>) -> Option<ServerDesktopSize> {
    honor.then(|| {
        let (width, height) = max.unwrap_or((8192, 8192));
        ServerDesktopSize { width, height }
    })
}

/// Drive a real IronRDP client through the full connect handshake (X.224 nego →
/// TLS upgrade → capability exchange → connection finalization) over `client_io`,
/// requesting a `client_w`×`client_h` desktop. Returns the negotiated desktop
/// size from the client's `ConnectionResult`. Must run inside a `LocalSet`
/// alongside the server's `run_connection`.
async fn drive_client(
    client_io: tokio::io::DuplexStream,
    client_w: u16,
    client_h: u16,
) -> anyhow::Result<(u16, u16)> {
    let (size, _framed) = connect_client(client_io, client_w, client_h).await?;
    Ok(size)
}

/// Same handshake as [`drive_client`], but generic over the transport and
/// returning the still-open framed TLS stream so a caller can keep the session
/// alive (and observe it being torn down). Used by the preemption test, which
/// needs a real TCP connection that outlives the handshake.
async fn connect_client<S>(
    client_io: S,
    client_w: u16,
    client_h: u16,
) -> anyhow::Result<((u16, u16), TokioFramed<tokio_rustls::client::TlsStream<S>>)>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + Sync + 'static,
{
    connect_client_with_cookie(client_io, client_w, client_h, None).await
}

/// [`connect_client`], presenting `cookie` in the Client Info PDU the way a client
/// auto-reconnecting after a dropped connection does.
async fn connect_client_with_cookie<S>(
    client_io: S,
    client_w: u16,
    client_h: u16,
    cookie: Option<ServerAutoReconnect>,
) -> anyhow::Result<((u16, u16), TokioFramed<tokio_rustls::client::TlsStream<S>>)>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + Sync + 'static,
{
    let (result, framed) =
        connect_client_with_config(client_io, client_config(client_w, client_h), cookie).await?;
    Ok((
        (result.desktop_size.width, result.desktop_size.height),
        framed,
    ))
}

/// The handshake behind [`connect_client_with_cookie`], with the caller's
/// client `config`, returning the client's whole `ConnectionResult`.
async fn connect_client_with_config<S>(
    client_io: S,
    config: Config,
    cookie: Option<ServerAutoReconnect>,
) -> anyhow::Result<(
    ironrdp_connector::ConnectionResult,
    TokioFramed<tokio_rustls::client::TlsStream<S>>,
)>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + Sync + 'static,
{
    connect_client_with_setup(client_io, config, |connector| match cookie {
        Some(cookie) => connector.with_auto_reconnect_cookie(cookie),
        None => connector,
    })
    .await
}

/// [`connect_client_with_config`], with `setup` adding to the connector (its
/// static channels, for example) before it connects.
async fn connect_client_with_setup<S>(
    client_io: S,
    config: Config,
    setup: impl FnOnce(ClientConnector) -> ClientConnector,
) -> anyhow::Result<(
    ironrdp_connector::ConnectionResult,
    TokioFramed<tokio_rustls::client::TlsStream<S>>,
)>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + Sync + 'static,
{
    // pre-TLS negotiation
    let mut connector = setup(ClientConnector::new(
        config,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    ));
    let mut framed = TokioFramed::new(client_io);
    let should_upgrade = ironrdp_tokio::connect_begin(&mut framed, &mut connector).await?;
    let initial = framed.into_inner_no_leftover();

    // TLS upgrade over the same duplex
    let mut tls_cfg = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(NoCertVerify))
        .with_no_client_auth();
    // CredSSP would forbid resumption; harmless to disable here regardless.
    tls_cfg.resumption = rustls::client::Resumption::disabled();
    let tls_connector = TlsConnector::from(Arc::new(tls_cfg));
    let server_name = rustls::pki_types::ServerName::try_from("localhost")?.to_owned();
    let tls_stream = tls_connector.connect(server_name, initial).await?;

    // finalize over TLS
    let upgraded = ironrdp_tokio::mark_as_upgraded(should_upgrade, &mut connector);
    let mut tls_framed = TokioFramed::new(tls_stream);
    let mut net = NoNetwork;
    let result = ironrdp_tokio::connect_finalize(
        upgraded,
        connector,
        &mut tls_framed,
        &mut net,
        "localhost".into(),
        // server_public_key: only used for CredSSP channel binding (off).
        Vec::new(),
        None,
    )
    .await?
    .into_connected()?;
    Ok((result, tls_framed))
}

/// Run one full client→server connect over an in-memory duplex with the given
/// `honor_client_desktop_size` and server-advertised bitmap `codecs`, returning
/// the negotiated desktop size the client sees. The server's own display is
/// fixed at `server_w`×`server_h`.
async fn negotiate(
    server_w: u16,
    server_h: u16,
    client_w: u16,
    client_h: u16,
    honor: bool,
    max: Option<(u16, u16)>,
    codecs: BitmapCodecs,
) -> anyhow::Result<(u16, u16)> {
    init_tracing();
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let mut server = build_test_server(server_w, server_h, honor, max, codecs);

    // The server's `run_connection` future is `!Send` (the vendored server uses
    // `Rc` internally), so it can't be `tokio::spawn`ed. Run it as a background
    // task on a `LocalSet` (the `#[tokio::test]` current-thread runtime) and
    // await ONLY the client. The two interleave over the duplex while the client
    // awaits; once the client has its result we abort the server task. (Awaiting
    // the client directly — rather than racing it against the server in
    // `select!` — avoids a false failure when the client finishing drops the
    // duplex and the server then ends with `Ok(Disconnect)`.)
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let server_task = tokio::task::spawn_local(async move {
                let _ = server.run_connection(server_io).await;
            });
            let size = drive_client(client_io, client_w, client_h).await;
            server_task.abort();
            size
        })
        .await
}

/// Multi-monitor (docs/multi-monitor-design.md, acceptor divergence 8): with
/// the monitor-layout option on, a client announcing two monitors gets a
/// desktop the size of their bounding box, past the per-desktop size cap,
/// and a Monitor Layout PDU listing its monitors as it sent them, including a
/// monitor at negative coordinates. With the option off it gets today's
/// single monitor, at a size the cap limits.
async fn negotiate_monitors(
    layout_option: bool,
) -> anyhow::Result<ironrdp_connector::ConnectionResult> {
    use ironrdp_pdu::gcc::{ClientMonitorData, Monitor, MonitorFlags};
    init_tracing();
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let mut server = RdpServer::builder()
        .with_addr((Ipv4Addr::LOCALHOST, 3389))
        .with_tls(server_tls_acceptor())
        .with_input_handler(TestInput)
        .with_display_handler(TestDisplay {
            size: ServerDesktopSize {
                width: 1024,
                height: 768,
            },
        })
        .with_bitmap_codecs(crate::bitmap_codecs())
        .with_honor_client_desktop_size(honor_client_size(true, Some((4096, 2304))))
        .with_honor_client_monitor_layout(layout_option)
        .with_connection_policy(ConnectionPolicy::Preempt)
        .build();
    // A 3440x1440 primary with a 1920x1080 monitor to its left, top-aligned.
    let mut config = client_config(5360, 1440);
    config.monitor_layout = Some(ClientMonitorData {
        monitors: vec![
            Monitor {
                left: 0,
                top: 0,
                right: 3439,
                bottom: 1439,
                flags: MonitorFlags::PRIMARY,
            },
            Monitor {
                left: -1920,
                top: 0,
                right: -1,
                bottom: 1079,
                flags: MonitorFlags::empty(),
            },
        ],
    });
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let server_task = tokio::task::spawn_local(async move {
                let _ = server.run_connection(server_io).await;
            });
            let result = connect_client_with_config(client_io, config, None).await;
            server_task.abort();
            result.map(|(result, _framed)| result)
        })
        .await
}

#[tokio::test]
async fn a_two_monitor_client_gets_its_monitor_layout() -> anyhow::Result<()> {
    let result = negotiate_monitors(true).await?;
    assert_eq!(
        (result.desktop_size.width, result.desktop_size.height),
        (5360, 1440)
    );
    let layout = result.monitor_layout.expect("a Monitor Layout PDU");
    let rects: Vec<_> = layout
        .monitors
        .iter()
        .map(|m| (m.left, m.top, m.right, m.bottom, m.flags.bits()))
        .collect();
    assert_eq!(rects, vec![(0, 0, 3439, 1439, 1), (-1920, 0, -1, 1079, 0)]);
    Ok(())
}

#[tokio::test]
async fn without_the_option_a_two_monitor_client_gets_one_monitor() -> anyhow::Result<()> {
    let result = negotiate_monitors(false).await?;
    // The desktop request is capped as a whole, as before.
    assert_eq!(
        (result.desktop_size.width, result.desktop_size.height),
        (4096, 1440)
    );
    let layout = result.monitor_layout.expect("a Monitor Layout PDU");
    assert_eq!(layout.monitors.len(), 1);
    assert_eq!(
        (layout.monitors[0].right, layout.monitors[0].bottom),
        (4095, 1439)
    );
    Ok(())
}

#[tokio::test]
async fn client_resolution_adopted_when_honored() -> anyhow::Result<()> {
    // Server display is 1024×768; client asks for 1920×1080. With honoring on,
    // the vendored acceptor negotiates the client's size in Demand Active.
    let (w, h) = negotiate(1024, 768, 1920, 1080, true, None, crate::bitmap_codecs()).await?;
    assert_eq!(
        (w, h),
        (1920, 1080),
        "client-requested size should be adopted"
    );
    Ok(())
}

#[tokio::test]
async fn client_resolution_clamped_to_operator_max() -> anyhow::Result<()> {
    // --max-client-size defense-in-depth: client asks for 1920x1080 but the
    // operator caps at 1280x800 -> the session is negotiated at the clamped
    // size (per-dimension), not the request and not the server's own size.
    let (w, h) = negotiate(
        1024,
        768,
        1920,
        1080,
        true,
        Some((1280, 800)),
        crate::bitmap_codecs(),
    )
    .await?;
    assert_eq!(
        (w, h),
        (1280, 800),
        "request above the operator max should be clamped per-dimension"
    );
    Ok(())
}

#[tokio::test]
async fn operator_max_does_not_touch_in_bounds_request() -> anyhow::Result<()> {
    // A request at/below the cap is adopted verbatim - the clamp only ever
    // lowers, it never alters a legit in-bounds request.
    let (w, h) = negotiate(
        1024,
        768,
        1920,
        1080,
        true,
        Some((2560, 1440)),
        crate::bitmap_codecs(),
    )
    .await?;
    assert_eq!(
        (w, h),
        (1920, 1080),
        "request within the operator max should be adopted unchanged"
    );
    Ok(())
}

#[tokio::test]
async fn server_size_kept_when_not_honored() -> anyhow::Result<()> {
    // Same request, honoring off → the client gets the server's own size,
    // proving the adopt is gated by the flag (not incidental).
    let (w, h) = negotiate(1024, 768, 1920, 1080, false, None, crate::bitmap_codecs()).await?;
    assert_eq!(
        (w, h),
        (1024, 768),
        "without honoring, server size is served"
    );
    Ok(())
}

#[tokio::test]
async fn server_advertises_macrdp_codecs_and_client_connects() -> anyhow::Result<()> {
    // Drive macrdp's REAL advertised codec set (`bitmap_codecs()`:
    // NSCodec + RemoteFx + Image RemoteFx + QOI + QOIZ) through the actual
    // Demand Active and confirm a real IronRDP client accepts it and completes
    // capability exchange. Regression guard that `bitmap_codecs()` stays a
    // wire-valid, encodable, client-acceptable capability set — a malformed
    // codec added in a future edit would break the handshake here.
    let (w, h) = negotiate(1280, 800, 1280, 800, false, None, crate::bitmap_codecs()).await?;
    assert_eq!(
        (w, h),
        (1280, 800),
        "connect should complete with macrdp's advertised codecs"
    );
    Ok(())
}

#[tokio::test]
async fn no_shared_codec_falls_back_and_connects() -> anyhow::Result<()> {
    // The server advertises ONLY NSCodec, which the IronRDP client does not
    // support, so client and server share no bitmap codec. The handshake must
    // still complete — the session simply falls back to raw/legacy
    // BitmapUpdate. (Codec *selection* — AVC420 over EGFX vs legacy — is
    // macOS-only and not reachable from this cross-platform harness; this
    // covers the negotiation-layer fallback: no common codec is not fatal.)
    let only_nscodec = BitmapCodecs(vec![Codec {
        id: 0,
        property: CodecProperty::NsCodec(NsCodec {
            is_dynamic_fidelity_allowed: false,
            is_subsampling_allowed: false,
            color_loss_level: 3,
        }),
    }]);
    let (w, h) = negotiate(1280, 800, 1280, 800, false, None, only_nscodec).await?;
    assert_eq!(
        (w, h),
        (1280, 800),
        "no-shared-codec connect should still complete (raw fallback)"
    );
    Ok(())
}

/// A client returning with an auto-reconnect cookie the server can't verify (one
/// issued before a server restart) still gets in, through a normal logon. That is
/// MS-RDPBCGR 3.3.5.3.11 and vendored divergence (30). Upstream denied it, and
/// FreeRDP then retried the same cookie about three times a second, which tripped
/// the auth lockout for its address (found live, 2026-10-28).
#[tokio::test]
async fn a_stale_auto_reconnect_cookie_falls_back_to_a_normal_logon() -> anyhow::Result<()> {
    init_tracing();
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    // A live session (see `KeepAliveSound`), so a served connection stays up and the
    // only way `run_connection` ends early is the cookie check denying it. The client
    // can't tell on its own: it counts as connected before the server checks the cookie.
    let mut server =
        build_test_server_full(3389, 1280, 800, false, None, crate::bitmap_codecs(), true);
    server.set_auto_reconnect_cookie(Some(ServerAutoReconnect {
        logon_id: 1,
        random_bits: [0x11; 16],
    }));
    let stale = ServerAutoReconnect {
        logon_id: 1,
        random_bits: [0x22; 16],
    };

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let server_task = tokio::task::spawn_local(async move { server.run_connection(server_io).await });
            let (size, _framed) = connect_client_with_cookie(client_io, 1280, 800, Some(stale)).await?;
            assert_eq!(size, (1280, 800));

            // Still serving a second later; a denied connection ends at once with an error.
            match tokio::time::timeout(std::time::Duration::from_secs(1), server_task).await {
                Err(_elapsed) => Ok(()),
                Ok(ended) => Err(anyhow::anyhow!(
                    "the server ended the connection instead of falling back to a normal logon: {ended:?}"
                )),
            }
        })
        .await
}

/// Layer-4 reconnect lifecycle soak: one long-lived server serves many
/// back-to-back client connections (like production's accept loop). Each
/// reconnect must still negotiate correctly — this guards the
/// per-connection-state-reset class of bugs (e.g. a flag left set by the
/// previous session corrupting the next one, the kind of regression that only
/// shows up on the 2nd+ connection). The requested size alternates so
/// re-adoption is exercised, not just a repeated identical connect. Count is
/// `MACRDP_SOAK_RECONNECTS` (default 25 — small + fast for CI); set it high
/// locally for a heavier stress run.
///
/// NOTE: this covers the *connection* lifecycle reachable from a cross-platform
/// harness. The full real-backend soak (ScreenCaptureKit capture loop, EGFX
/// encode/ship, RDPSND, drive-mount cleanup over a multi-hour session) needs a
/// TCC-granted Mac + a real client and stays a manual/local procedure — see the
/// module docs.
#[tokio::test]
async fn server_survives_many_reconnects() -> anyhow::Result<()> {
    use anyhow::Context as _;
    init_tracing();

    let n: usize = std::env::var("MACRDP_SOAK_RECONNECTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(25);

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            // One server, honoring client size, reused across every reconnect.
            let mut server = build_test_server(1024, 768, true, None, crate::bitmap_codecs());
            for i in 0..n {
                // Alternate the requested size so each reconnect re-adopts a
                // (possibly different) resolution rather than repeating one.
                let (cw, ch) = if i % 2 == 0 {
                    (1920, 1080)
                } else {
                    (1280, 800)
                };
                let (client_io, server_io) = tokio::io::duplex(64 * 1024);
                // Move the server into a task serving exactly this one
                // connection, then hand it back: `run_connection` returns once
                // the client drops the duplex (when `drive_client` completes).
                let task = tokio::task::spawn_local(async move {
                    let _ = server.run_connection(server_io).await;
                    server
                });
                let (w, h) = drive_client(client_io, cw, ch)
                    .await
                    .with_context(|| format!("reconnect iteration {i}"))?;
                assert_eq!((w, h), (cw, ch), "reconnect {i} negotiated the wrong size");
                server = task.await.context("server task ended unexpectedly")?;
            }
            Ok(())
        })
        .await
}

/// A second client connecting while a session is live must TAKE OVER: the old
/// session is dropped and the newcomer completes its handshake. Before the
/// accept loop learned to preempt, it `await`ed the whole connection, so the
/// second client sat unserved in the TCP backlog — from the user's side, a
/// silent hang until the first client left.
///
/// This is the one test that drives the real `RdpServer::run` accept loop over
/// real TCP (every other test here calls `run_connection` over a duplex), since
/// preemption lives in that loop.
#[tokio::test]
async fn second_client_preempts_the_live_session() -> anyhow::Result<()> {
    init_tracing();

    let (mut source, addr) = loopback_source().await?;

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            // A live session (see `KeepAliveSound`) to preempt.
            let mut server = build_test_server_full(
                addr.port(),
                1024,
                768,
                true,
                None,
                crate::bitmap_codecs(),
                true,
            );
            let server_task = tokio::task::spawn_local(async move {
                let _ = server.serve(&mut source).await;
            });

            // First client: connect and keep the session open.
            let a = connect_with_retry(addr).await?;
            let (size_a, mut framed_a) = connect_client(a, 1280, 800).await?;
            assert_eq!(
                size_a,
                (1280, 800),
                "first client should be served normally"
            );

            // Second client, while the first is still connected: it must be
            // served, not queued behind the live session.
            let b = connect_with_retry(addr).await?;
            let (size_b, _framed_b) = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                connect_client(b, 1920, 1080),
            )
            .await
            .map_err(|_| {
                anyhow::anyhow!("second client hung — the accept loop did not preempt the session")
            })??;
            assert_eq!(
                size_b,
                (1920, 1080),
                "second client should complete its own handshake"
            );

            // ...and the first session is told WHY it's going away, then torn
            // down. The reason matters as much as the teardown: macrdp
            // provisions the auto-reconnect cookie by default, so a client
            // dropped with no explanation just reconnects a second later and
            // preempts back — an infinite ping-pong (observed live before this
            // was added). ERRINFO_DISCONNECTED_BY_OTHERCONNECTION is what tells
            // it to stay away.
            let mut saw_eviction_reason = false;
            let closed = loop {
                let read =
                    tokio::time::timeout(std::time::Duration::from_secs(10), framed_a.read_pdu())
                        .await
                        .map_err(|_| {
                            anyhow::anyhow!("first session was left alive after being preempted")
                        })?;
                match read {
                    Ok((_action, bytes)) => {
                        if is_disconnected_by_other_connection(&bytes) {
                            saw_eviction_reason = true;
                        }
                    }
                    // Socket closed — the session is gone.
                    Err(e) => break e,
                }
            };
            assert!(
                saw_eviction_reason,
                "the preempted session must be told it was replaced \
                 (ERRINFO_DISCONNECTED_BY_OTHERCONNECTION) so it doesn't auto-reconnect and \
                 preempt straight back; instead the connection just closed with {closed:?}"
            );

            server_task.abort();
            anyhow::Ok(())
        })
        .await
}

/// Is this raw server PDU a Server Set Error Info carrying
/// `ERRINFO_DISCONNECTED_BY_OTHERCONNECTION` (MS-RDPBCGR 2.2.5.1.1) — i.e. the
/// "another connection took your session" notice? Anything that isn't that
/// exact PDU (including anything that fails to decode — the session is full of
/// unrelated traffic) is simply `false`.
fn is_disconnected_by_other_connection(bytes: &[u8]) -> bool {
    use ironrdp_core::decode;
    use ironrdp_pdu::mcs::McsMessage;
    use ironrdp_pdu::rdp::headers::{ShareControlPdu, ShareDataPdu};
    use ironrdp_pdu::rdp::server_error_info::{ErrorInfo, ProtocolIndependentCode};
    use ironrdp_pdu::x224::X224;

    let Ok(x224) = decode::<X224<McsMessage<'_>>>(bytes) else {
        return false;
    };
    let McsMessage::SendDataIndication(data) = x224.0 else {
        return false;
    };
    let Ok(ctrl) = decode::<ironrdp_pdu::rdp::headers::ShareControlHeader>(&data.user_data) else {
        return false;
    };
    let ShareControlPdu::Data(share_data) = ctrl.share_control_pdu else {
        return false;
    };
    matches!(
        share_data.share_data_pdu,
        ShareDataPdu::ServerSetErrorInfo(pdu)
            if pdu.0
                == ErrorInfo::ProtocolIndependentCode(
                    ProtocolIndependentCode::DisconnectedByOtherconnection
                )
    )
}

/// A `ConnectionHandler` that accepts exactly the first connection it sees
/// and rejects every one after — standing in for macrdp's own
/// `AuthGuardHandler` (per-source-IP rate-limit/lockout) rejecting a
/// preempting candidate.
struct RejectAfterFirst {
    accepted_once: bool,
}

impl ConnectionHandler for RejectAfterFirst {
    fn on_accept(&mut self, _peer: SocketAddr) -> bool {
        !core::mem::replace(&mut self.accepted_once, true)
    }
}

/// A candidate that speaks RDP (passes the TPKT probe) but that `on_accept`
/// would reject — e.g. an IP the auth guard has already locked out — must
/// NOT be allowed to preempt the live session. `on_accept` has to run, and be
/// honored, before the preemption is committed, or the guard's rejection
/// would only be observed after the damage (evicting a real session) is
/// already done. Regression guard for the ordering bug caught in review on
/// the upstreamed shape of this fix, Devolutions/IronRDP#1476.
#[tokio::test]
async fn preemption_does_not_evict_a_session_the_handler_would_reject() -> anyhow::Result<()> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    init_tracing();

    let (mut source, addr) = loopback_source().await?;

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let display = TestDisplay {
                size: ServerDesktopSize {
                    width: 1024,
                    height: 768,
                },
            };
            let sound: Box<dyn ironrdp_server::SoundServerFactory> =
                Box::new(KeepAliveSound { audio_sender: None });
            let mut server = RdpServer::builder()
                .with_addr((Ipv4Addr::LOCALHOST, addr.port()))
                .with_tls(server_tls_acceptor())
                .with_input_handler(TestInput)
                .with_display_handler(display)
                .with_sound_factory(Some(sound))
                .with_bitmap_codecs(crate::bitmap_codecs())
                .with_connection_handler(Some(Box::new(RejectAfterFirst {
                    accepted_once: false,
                })))
                .with_honor_client_desktop_size(honor_client_size(true, None))
                .with_connection_policy(ConnectionPolicy::Preempt)
                .build();

            let server_task = tokio::task::spawn_local(async move {
                let _ = server.serve(&mut source).await;
            });

            // Client A: the live session under test — a real, completed
            // handshake kept open via `KeepAliveSound`, same as the sibling
            // preemption test.
            let a = connect_with_retry(addr).await?;
            let (_size_a, mut framed_a) = connect_client(a, 1280, 800).await?;

            // Client B: the preempting candidate. It DOES speak RDP (a valid
            // TPKT header), but `RejectAfterFirst` rejects every accept after
            // the first, so it must never be allowed to preempt client A.
            let mut client_b = connect_with_retry(addr).await?;
            client_b.write_all(&[0x03, 0x00]).await?;

            // Client B should be dropped by the server (on_accept rejected
            // it): its read side observes the connection closing. The
            // server's TPKT probe `peek()`s those 2 bytes without consuming
            // them, so a close with unread data queued can surface as a
            // reset instead of a clean EOF, platform-dependently — either is
            // "the server dropped this connection."
            let mut buf = [0u8; 1];
            let client_b_read =
                tokio::time::timeout(std::time::Duration::from_secs(5), client_b.read(&mut buf)).await;
            assert!(
                matches!(client_b_read, Ok(Ok(0)) | Ok(Err(_))),
                "the rejected candidate's connection should be closed by the server, got {client_b_read:?}"
            );

            // Client A must still be alive: reads see no EOF or error (no
            // disconnect) rather than observing the server having dropped it
            // to serve the (rejected) client B.
            let client_a_still_alive =
                stays_open(&mut framed_a, std::time::Duration::from_millis(500)).await;
            assert!(
                client_a_still_alive.is_ok(),
                "the live session must survive a preemption attempt the handler rejected, got {client_a_still_alive:?}"
            );

            server_task.abort();
            anyhow::Ok(())
        })
        .await
}

/// A `ConnectionHandler` that always accepts, but counts how many times
/// `on_accept` fires — via a shared counter, since the handler itself is
/// moved into the server and the test can't reach back into it directly.
struct CountingAccepts {
    count: Arc<core::sync::atomic::AtomicU32>,
}

impl ConnectionHandler for CountingAccepts {
    fn on_accept(&mut self, _peer: SocketAddr) -> bool {
        self.count
            .fetch_add(1, core::sync::atomic::Ordering::SeqCst);
        true
    }
}

/// A winning preemption candidate must clear `on_accept` exactly ONCE for the
/// one physical connection it is — not once as a candidate during the race
/// and again when it's served from the `pending` slot on the next loop
/// iteration. `on_accept` is stateful for macrdp's real handler
/// (`AuthGuardHandler` records the accept toward its per-source-IP
/// rate-limit window and writes an audit line), so a double call would
/// silently inflate both for a single real connection attempt.
#[tokio::test]
async fn a_preempting_candidate_clears_on_accept_exactly_once() -> anyhow::Result<()> {
    init_tracing();

    let (mut source, addr) = loopback_source().await?;

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let accept_count = Arc::new(core::sync::atomic::AtomicU32::new(0));

            let display = TestDisplay {
                size: ServerDesktopSize {
                    width: 1024,
                    height: 768,
                },
            };
            let sound: Box<dyn ironrdp_server::SoundServerFactory> =
                Box::new(KeepAliveSound { audio_sender: None });
            let mut server = RdpServer::builder()
                .with_addr((Ipv4Addr::LOCALHOST, addr.port()))
                .with_tls(server_tls_acceptor())
                .with_input_handler(TestInput)
                .with_display_handler(display)
                .with_sound_factory(Some(sound))
                .with_bitmap_codecs(crate::bitmap_codecs())
                .with_connection_handler(Some(Box::new(CountingAccepts {
                    count: Arc::clone(&accept_count),
                })))
                .with_honor_client_desktop_size(honor_client_size(true, None))
                .with_connection_policy(ConnectionPolicy::Preempt)
                .build();

            let server_task = tokio::task::spawn_local(async move {
                let _ = server.serve(&mut source).await;
            });

            // Client A: the live session.
            let a = connect_with_retry(addr).await?;
            let (_size_a, _framed_a) = connect_client(a, 1280, 800).await?;
            assert_eq!(
                accept_count.load(core::sync::atomic::Ordering::SeqCst),
                1,
                "on_accept should have fired exactly once for client A"
            );

            // Client B: preempts client A.
            let b = connect_with_retry(addr).await?;
            let (_size_b, _framed_b) = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                connect_client(b, 1920, 1080),
            )
            .await
            .map_err(|_| anyhow::anyhow!("second client hung"))??;

            assert_eq!(
                accept_count.load(core::sync::atomic::Ordering::SeqCst),
                2,
                "on_accept should have fired exactly once for the winning candidate \
                 (once during the race, not again when served from `pending`)"
            );

            server_task.abort();
            anyhow::Ok(())
        })
        .await
}

/// The safety net under the eviction-reason fix: a peer that was JUST evicted
/// must not be able to immediately preempt its way back in.
///
/// This reproduces the live failure that motivated it. macrdp provisions the
/// auto-reconnect cookie by default, so an evicted client reconnects ~1 s
/// later; before this, that reconnect simply preempted the client that had
/// replaced it, which then reconnected and preempted back — an endless
/// ping-pong at ~1-2 s per cycle. `ERRINFO_DISCONNECTED_BY_OTHERCONNECTION`
/// (asserted in `second_client_preempts_the_live_session`) is the real fix,
/// but it depends on the client honoring it; this bounds the damage if one
/// doesn't.
///
/// Note every peer here is `127.0.0.1`, which is precisely the case the net
/// keys on (source IP — the source PORT changes on every reconnect, so it
/// can't be part of the key).
#[tokio::test]
async fn a_just_evicted_peer_cannot_immediately_preempt_back() -> anyhow::Result<()> {
    init_tracing();

    let (mut source, addr) = loopback_source().await?;

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let mut server = build_test_server_full(
                addr.port(),
                1024,
                768,
                true,
                None,
                crate::bitmap_codecs(),
                true,
            );
            let server_task = tokio::task::spawn_local(async move {
                let _ = server.serve(&mut source).await;
            });

            // A connects, then B preempts it — the normal takeover.
            let a = connect_with_retry(addr).await?;
            let (_size_a, _framed_a) = connect_client(a, 1280, 800).await?;

            let b = connect_with_retry(addr).await?;
            let (_size_b, mut framed_b) = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                connect_client(b, 1920, 1080),
            )
            .await
            .map_err(|_| anyhow::anyhow!("B hung instead of preempting A"))??;

            // Now A "auto-reconnects" immediately, exactly as it did live.
            // It must NOT be allowed to take the session back from B.
            let a2 = connect_with_retry(addr).await?;
            let bounced = tokio::time::timeout(
                std::time::Duration::from_secs(3),
                connect_client(a2, 1280, 800),
            )
            .await;
            assert!(
                matches!(bounced, Ok(Err(_)) | Err(_)),
                "a just-evicted peer must not complete a handshake and retake the session, got a \
                 successful connect back"
            );

            // ...and B is still alive: reads see no EOF or error
            // rather than reporting the session was torn down under it.
            let b_still_alive =
                stays_open(&mut framed_b, std::time::Duration::from_millis(500)).await;
            assert!(
                b_still_alive.is_ok(),
                "B's session must survive the evicted peer's reconnect, got {b_still_alive:?}"
            );

            server_task.abort();
            anyhow::Ok(())
        })
        .await
}

/// A silent candidate MUST NOT be able to wedge the accept loop.
///
/// `negotiate_candidate` blocks on socket reads from a peer that has not
/// authenticated. Before `CANDIDATE_NEGOTIATION_TIMEOUT` /
/// `CANDIDATE_HANDOFF_GRACE` (vendored divergence 23) the probe was awaited
/// unbounded: a peer that completed the TCP handshake and then sent NOTHING
/// parked it forever, and once the live session ended the accept loop blocked
/// on the handoff await with no `select!` left — no further accepts, no event
/// drain, so the server stopped answering entirely until restarted. That is an
/// unauthenticated remote denial of service, and the health watchdog does not
/// catch it (the tokio runtime stays healthy; only the accept loop is stuck).
///
/// Drive exactly that: a live session, a silent candidate, end the session, and
/// require the server to still accept a fresh client afterwards.
#[tokio::test]
async fn a_silent_candidate_cannot_wedge_the_accept_loop() -> anyhow::Result<()> {
    init_tracing();

    let (mut source, addr) = loopback_source().await?;

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let mut server = build_test_server_full(
                addr.port(),
                1024,
                768,
                true,
                None,
                crate::bitmap_codecs(),
                true,
            );
            let server_task = tokio::task::spawn_local(async move {
                let _ = server.serve(&mut source).await;
            });

            // A: the live session.
            let a = connect_with_retry(addr).await?;
            let (_size_a, framed_a) = connect_client(a, 1280, 800).await?;

            // B: connects and says NOTHING, parking the candidate probe
            // mid-negotiation.
            let _silent = connect_with_retry(addr).await?;
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;

            // The live session ends. This is the branch that used to await the
            // probe unbounded and never come back.
            drop(framed_a);

            // The server must still accept and serve a fresh client. With the
            // unbounded await this never completes.
            let c = connect_with_retry(addr).await?;
            let served = tokio::time::timeout(
                std::time::Duration::from_secs(15),
                connect_client(c, 1280, 800),
            )
            .await;
            let outcome = match &served {
                Ok(Ok(_)) => "served",
                Ok(Err(e)) => &format!("handshake error: {e}"),
                Err(_) => "TIMED OUT — the loop never accepted it",
            };
            assert!(
                matches!(served, Ok(Ok(_))),
                "the accept loop was wedged by an unauthenticated silent peer; a later client got {outcome}"
            );

            server_task.abort();
            anyhow::Ok(())
        })
        .await
}

#[cfg(target_os = "macos")] // crate::h264 is macOS-only
/// A test server like [`build_test_server_full`] (keep-alive sound, so a
/// session stays up) with macrdp's real H.264 `Gfx` as its EGFX factory.
fn build_test_server_with_gfx(port: u16, gfx: crate::h264::Gfx) -> RdpServer {
    let display = TestDisplay {
        size: ServerDesktopSize {
            width: 1024,
            height: 768,
        },
    };
    RdpServer::builder()
        .with_addr((Ipv4Addr::LOCALHOST, port))
        .with_tls(server_tls_acceptor())
        .with_input_handler(TestInput)
        .with_display_handler(display)
        .with_sound_factory(Some(Box::new(KeepAliveSound { audio_sender: None })))
        .with_bitmap_codecs(crate::bitmap_codecs())
        .with_gfx_factory(Some(Box::new(gfx)))
        // Without this the default `Queue` policy never starts a candidate, and
        // the bare-connect assertion below would pass without testing anything.
        .with_connection_policy(ConnectionPolicy::Preempt)
        .build()
}

#[cfg(target_os = "macos")] // crate::h264 is macOS-only
fn test_gfx() -> crate::h264::Gfx {
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
    crate::h264::Gfx::new(
        crate::capture::SharedDesktopSize::new(1024, 768),
        30,
        5_000_000,
        2.0,
        2,
        0, // tcp_max_unacked_frames: off
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
        true,
        Arc::new(AtomicU64::new(0)),
        Arc::new(AtomicU32::new(0)),
    )
}

#[cfg(target_os = "macos")] // crate::h264 is macOS-only
/// Wait (briefly) for the H.264 pipeline's active connection to become
/// something other than `not`.
async fn wait_for_active_connection(
    gfx: &crate::h264::Gfx,
    not: Option<usize>,
) -> anyhow::Result<usize> {
    for _ in 0..250 {
        match gfx.active_connection() {
            Some(id) if Some(id) != not => return Ok(id),
            _ => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
        }
    }
    anyhow::bail!("the H.264 pipeline never switched to a new connection")
}

/// A bare TCP connect during a live session must not touch the live session's
/// H.264 state. The accept loop starts a preemption candidate for any peer
/// `on_accept` lets through, and building the candidate's channels used to
/// replace the process-wide EGFX context with a fresh, not-ready one — so the
/// live session silently fell back to legacy bitmaps under its still-mapped
/// EGFX surface, before the peer had sent a single byte. A candidate that does
/// win must still get a fresh context of its own.
#[cfg(target_os = "macos")] // crate::h264 is macOS-only
#[tokio::test]
async fn a_bare_connect_does_not_replace_the_live_h264_context() -> anyhow::Result<()> {
    init_tracing();

    let (mut source, addr) = loopback_source().await?;

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let gfx = test_gfx();
            let mut server = build_test_server_with_gfx(addr.port(), gfx.clone());
            let server_task = tokio::task::spawn_local(async move {
                let _ = server.serve(&mut source).await;
            });

            // A: the live session.
            let a = connect_with_retry(addr).await?;
            let (_size_a, _framed_a) = connect_client(a, 1280, 800).await?;
            let live = wait_for_active_connection(&gfx, None).await?;

            // `nc`: connect, send nothing. The candidate's channels are built
            // straight away, before it negotiates anything.
            let bare = connect_with_retry(addr).await?;
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            assert_eq!(
                gfx.active_connection(),
                Some(live),
                "a bare TCP connect replaced the live session's H.264 context"
            );

            // The bare peer goes away; the live session is still the one served.
            drop(bare);
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            assert_eq!(gfx.active_connection(), Some(live));

            // A real client that preempts gets a fresh context of its own.
            let b = connect_with_retry(addr).await?;
            let (_size_b, _framed_b) = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                connect_client(b, 1920, 1080),
            )
            .await
            .map_err(|_| anyhow::anyhow!("the preempting client was never served"))??;
            let winner = wait_for_active_connection(&gfx, Some(live)).await?;
            assert_ne!(winner, live);

            server_task.abort();
            anyhow::Ok(())
        })
        .await
}

/// A loopback listener the test keeps bound for the server's whole life, served
/// through `RdpServer::serve`, which is what `run` does after binding. The tests
/// used to reserve a port by binding a probe and dropping it before `run`
/// bound the port itself, and a test running in parallel could take the port in
/// between: the client then reached the wrong server and the connection was
/// reset (seen once on macOS CI). A listener that is never released can't race.
struct LoopbackSource {
    listener: tokio::net::TcpListener,
}

#[async_trait::async_trait]
impl ironrdp_server::ConnectionSource for LoopbackSource {
    type Stream = tokio::net::TcpStream;

    async fn accept(
        &mut self,
    ) -> std::io::Result<Option<ironrdp_server::IncomingConnection<tokio::net::TcpStream>>> {
        // `TcpListener::accept` is cancel safe, as `ConnectionSource` requires.
        let (stream, peer) = self.listener.accept().await?;
        // As `run`'s own source does.
        stream.set_nodelay(true)?;
        let local = stream.local_addr()?;
        Ok(Some(
            ironrdp_server::IncomingConnection::new(
                stream,
                ironrdp_server::TransportTls::Managed,
                Some(peer),
            )
            .with_local_addr(local),
        ))
    }
}

/// Binds an ephemeral loopback port and keeps it bound (see `LoopbackSource`).
async fn loopback_source() -> anyhow::Result<(LoopbackSource, SocketAddr)> {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let addr = listener.local_addr()?;
    Ok((LoopbackSource { listener }, addr))
}

/// The server needs a moment to start serving after it is spawned; retry briefly
/// so the test isn't racy on a loaded machine.
async fn connect_with_retry(addr: SocketAddr) -> anyhow::Result<tokio::net::TcpStream> {
    for _ in 0..100 {
        match tokio::net::TcpStream::connect(addr).await {
            Ok(stream) => return Ok(stream),
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
        }
    }
    anyhow::bail!("server never started listening on {addr}")
}

/// The wheel-rotation delta must survive the PDU round-trip unchanged, and in
/// particular a DOWNWARD scroll must not be inflated.
///
/// History (macrdp issue #113, twice): MS-RDPBCGR's WheelRotationMask (0x01FF)
/// is a 9-bit TWO'S-COMPLEMENT field, so byte 0xFF with WHEEL_NEGATIVE set
/// means -1. `ironrdp-pdu` originally decoded it as sign-magnitude (`-(byte)`),
/// yielding -255, and the vendored server compensated (`-v - 256`). Upstream
/// then fixed its decode at the a5d1c682 pin — at which point the compensation
/// DOUBLE-corrected and every gentle downward tick became -255 again, i.e. a
/// max-speed scroll, while upward (positive, untouched) stayed fine. That
/// asymmetry is the fingerprint of this bug.
///
/// This pins the end-to-end contract instead of either half, so a future pin
/// bump that changes upstream's decode — in either direction — fails here
/// rather than in the user's hands.
#[test]
fn wheel_rotation_survives_the_pdu_round_trip_in_both_directions() {
    use ironrdp_pdu::input::mouse::{MousePdu, PointerFlags};
    use ironrdp_server::MouseEvent;

    for units in [-1_i16, -3, -120, 1, 3, 120] {
        let mut flags = PointerFlags::VERTICAL_WHEEL;
        if units < 0 {
            flags |= PointerFlags::WHEEL_NEGATIVE;
        }
        let pdu = MousePdu {
            flags,
            number_of_wheel_rotation_units: units,
            x_position: 0,
            y_position: 0,
        };

        let encoded = ironrdp_core::encode_vec(&pdu).expect("encode mouse pdu");
        let decoded: MousePdu = ironrdp_core::decode(&encoded).expect("decode mouse pdu");

        match MouseEvent::from(decoded) {
            MouseEvent::VerticalScroll { value } => assert_eq!(
                value, units,
                "wheel delta {units} came back as {value}: a scroll-down that is \
                 inflated while scroll-up is correct means the vendored \
                 two's-complement compensation is being applied on top of an \
                 already-correct upstream decode (macrdp #113)"
            ),
            other => panic!("expected VerticalScroll for {units}, got {other:?}"),
        }
    }
}

/// Input must keep flowing while a server write is blocked on a client that is
/// not reading. `dispatch_events` holds the server lock across its socket
/// writes, and the PDU loop used to need that lock for every PDU it read, so a
/// stalled write froze input until the client drained its socket.
#[tokio::test]
async fn input_is_read_while_a_server_write_is_blocked() -> anyhow::Result<()> {
    use ironrdp_pdu::input::fast_path::{FastPathInput, FastPathInputEvent, KeyboardFlags};
    use tokio::io::AsyncWriteExt as _;

    struct ForwardInput(tokio::sync::mpsc::UnboundedSender<KeyboardEvent>);
    impl RdpServerInputHandler for ForwardInput {
        fn keyboard(&mut self, e: KeyboardEvent) {
            let _ = self.0.send(e);
        }
        fn mouse(&mut self, _e: MouseEvent) {}
    }

    /// Sends full-screen frames forever, so a client that stops reading
    /// leaves the server's socket write blocked. Each frame differs from the
    /// last, because the bitmap encoder skips an unchanged frame.
    struct FloodUpdates(usize);
    #[async_trait::async_trait]
    impl RdpServerDisplayUpdates for FloodUpdates {
        async fn next_update(&mut self) -> ironrdp_server::ServerResult<Option<DisplayUpdate>> {
            tokio::task::yield_now().await;
            const SIDE: std::num::NonZeroU16 = std::num::NonZeroU16::new(256).unwrap();
            const STRIDE: std::num::NonZeroUsize = std::num::NonZeroUsize::new(256 * 4).unwrap();
            let data: Vec<u8> = (0..STRIDE.get() * usize::from(SIDE.get()))
                .map(|i| ((i * 7919 + self.0) % 251) as u8)
                .collect();
            self.0 += 1;
            Ok(Some(DisplayUpdate::Bitmap(ironrdp_server::BitmapUpdate {
                x: 0,
                y: 0,
                width: SIDE,
                height: SIDE,
                format: ironrdp_server::PixelFormat::BgrA32,
                data: data.into(),
                stride: STRIDE,
            })))
        }
    }

    struct FloodDisplay;
    #[async_trait::async_trait]
    impl RdpServerDisplay for FloodDisplay {
        async fn size(&mut self) -> ServerDesktopSize {
            ServerDesktopSize {
                width: 256,
                height: 256,
            }
        }
        async fn updates(
            &mut self,
            _ctx: ironrdp_server::DisplayContext,
        ) -> ironrdp_server::ServerResult<Box<dyn RdpServerDisplayUpdates>> {
            Ok(Box::new(FloodUpdates(0)))
        }
    }

    init_tracing();
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let (input_tx, mut input_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut server = RdpServer::builder()
        .with_addr((Ipv4Addr::LOCALHOST, 3389))
        .with_tls(server_tls_acceptor())
        .with_input_handler(ForwardInput(input_tx))
        .with_display_handler(FloodDisplay)
        .with_sound_factory(Some(Box::new(KeepAliveSound { audio_sender: None })))
        .with_bitmap_codecs(BitmapCodecs(Vec::new()))
        .build();
    let events = server.event_sender().clone();

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let server_task = tokio::task::spawn_local(async move {
                let _ = server.run_connection(server_io).await;
            });
            let (_size, framed) = connect_client(client_io, 256, 256).await?;
            let (mut stream, _leftover) = framed.into_inner();

            // Stop reading so the frames fill the pipe, then queue an event
            // whose write takes the server lock and blocks behind them.
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            events
                .send(ironrdp_server::ServerEvent::EvictedByOtherConnection)
                .map_err(|_| anyhow::anyhow!("server event channel closed"))?;
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;

            let key = FastPathInput::single(FastPathInputEvent::KeyboardEvent(
                KeyboardFlags::empty(),
                0x1e,
            ));
            stream.write_all(&ironrdp_core::encode_vec(&key)?).await?;
            stream.flush().await?;

            let received =
                tokio::time::timeout(std::time::Duration::from_secs(2), input_rx.recv()).await;
            server_task.abort();
            assert!(
                matches!(received, Ok(Some(_))),
                "a key press sent while a server write was blocked never reached the input handler"
            );
            anyhow::Ok(())
        })
        .await
}

/// A pointer update with no payload (hidden, default) must still reach the
/// client. Upstream's fast-path fragmenter before #2274 stopped on an empty
/// payload and wrote nothing, so `HidePointer` and `DefaultPointer` were
/// silently dropped (server divergence (31) until the 79e763a0 pin, which has
/// upstream's fix).
#[tokio::test]
async fn hidden_and_default_pointer_updates_reach_the_client() -> anyhow::Result<()> {
    use ironrdp_core::{Decode as _, ReadCursor};
    use ironrdp_pdu::fast_path::{FastPathHeader, FastPathUpdatePdu, UpdateCode};

    struct PointerUpdates(Vec<DisplayUpdate>);
    #[async_trait::async_trait]
    impl RdpServerDisplayUpdates for PointerUpdates {
        async fn next_update(&mut self) -> ironrdp_server::ServerResult<Option<DisplayUpdate>> {
            if let Some(update) = self.0.pop() {
                return Ok(Some(update));
            }
            std::future::pending::<()>().await;
            Ok(None)
        }
    }

    struct PointerDisplay;
    #[async_trait::async_trait]
    impl RdpServerDisplay for PointerDisplay {
        async fn size(&mut self) -> ServerDesktopSize {
            ServerDesktopSize {
                width: 256,
                height: 256,
            }
        }
        async fn updates(
            &mut self,
            _ctx: ironrdp_server::DisplayContext,
        ) -> ironrdp_server::ServerResult<Box<dyn RdpServerDisplayUpdates>> {
            // Popped from the back: hidden first, then default.
            Ok(Box::new(PointerUpdates(vec![
                DisplayUpdate::DefaultPointer,
                DisplayUpdate::HidePointer,
            ])))
        }
    }

    init_tracing();
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let mut server = RdpServer::builder()
        .with_addr((Ipv4Addr::LOCALHOST, 3389))
        .with_tls(server_tls_acceptor())
        .with_no_input()
        .with_display_handler(PointerDisplay)
        .with_sound_factory(Some(Box::new(KeepAliveSound { audio_sender: None })))
        .with_bitmap_codecs(BitmapCodecs(Vec::new()))
        .build();

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let server_task = tokio::task::spawn_local(async move {
                let _ = server.run_connection(server_io).await;
            });
            let (_size, mut framed) = connect_client(client_io, 256, 256).await?;

            let mut codes = Vec::new();
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
            while codes.len() < 2 {
                let Ok(read) = tokio::time::timeout_at(deadline, framed.read_pdu()).await else {
                    break;
                };
                let (action, bytes) = read?;
                if action != ironrdp_pdu::Action::FastPath {
                    continue;
                }
                let mut cursor = ReadCursor::new(&bytes);
                FastPathHeader::decode(&mut cursor)?;
                while !cursor.is_empty() {
                    let update = FastPathUpdatePdu::decode(&mut cursor)?;
                    if matches!(
                        update.update_code,
                        UpdateCode::HiddenPointer | UpdateCode::DefaultPointer
                    ) {
                        // A First/Next fragment would leave a real client
                        // waiting for the rest; it has to be one Single frame.
                        assert_eq!(
                            update.fragmentation,
                            ironrdp_pdu::fast_path::Fragmentation::Single
                        );
                        codes.push(update.update_code);
                    }
                }
            }
            server_task.abort();
            assert_eq!(
                codes,
                [UpdateCode::HiddenPointer, UpdateCode::DefaultPointer],
                "empty-payload pointer updates never reached the client"
            );
            anyhow::Ok(())
        })
        .await
}

/// A peer that sends an X.224 Connection Request and then goes silent must not
/// hold the serving connection forever (#186): the pre-finalize phase is
/// bounded by upstream's `NEGOTIATION_TIMEOUT` (60 s, #2432; server divergence
/// (32) until the 79e763a0 pin). The clock is paused, so the wait is virtual.
#[tokio::test(start_paused = true)]
async fn a_silent_peer_cannot_hold_the_serving_connection() -> anyhow::Result<()> {
    use ironrdp_pdu::nego::{ConnectionRequest, RequestFlags, SecurityProtocol};
    use ironrdp_pdu::x224::X224;
    use tokio::io::AsyncWriteExt as _;

    init_tracing();
    let (mut client_io, server_io) = tokio::io::duplex(16 * 1024);
    let mut server = RdpServer::builder()
        .with_addr((Ipv4Addr::LOCALHOST, 3389))
        .with_tls(server_tls_acceptor())
        .with_no_input()
        .with_display_handler(TestDisplay {
            size: ServerDesktopSize {
                width: 1024,
                height: 768,
            },
        })
        .with_bitmap_codecs(BitmapCodecs(Vec::new()))
        .build();

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let server_task = tokio::task::spawn_local(async move {
                let _ = server.run_connection(server_io).await;
            });

            let request = X224(ConnectionRequest {
                nego_data: None,
                flags: RequestFlags::empty(),
                protocol: SecurityProtocol::SSL | SecurityProtocol::HYBRID,
                correlation_info: None,
            });
            client_io.write_all(&ironrdp_core::encode_vec(&request)?).await?;
            client_io.flush().await?;

            // Still waiting just short of the budget: a slow human typing a
            // password inside this phase must not be cut off early.
            tokio::time::sleep(std::time::Duration::from_secs(59)).await;
            assert!(
                !server_task.is_finished(),
                "the serving connection gave up before the 60 s budget"
            );

            let done = tokio::time::timeout(std::time::Duration::from_secs(5), server_task).await;
            assert!(
                done.is_ok(),
                "a peer that went silent after its Connection Request still holds the serving connection"
            );
            drop(client_io);
            anyhow::Ok(())
        })
        .await
}

/// A do-nothing client DVC, so the client accepts the server's Create Request
/// for the channel `NAME` names. The two audio channels need distinct types,
/// because the client keys its pre-registered DVCs on the Rust type.
struct NamedDvc<const LOSSY: bool>;

impl<const LOSSY: bool> ironrdp_dvc::DvcProcessor for NamedDvc<LOSSY> {
    fn channel_name(&self) -> &str {
        if LOSSY {
            "AUDIO_PLAYBACK_LOSSY_DVC"
        } else {
            "AUDIO_PLAYBACK_DVC"
        }
    }

    fn start(&mut self, _channel_id: u32) -> ironrdp_pdu::PduResult<Vec<ironrdp_dvc::DvcMessage>> {
        Ok(Vec::new())
    }

    fn process(
        &mut self,
        _channel_id: u32,
        _payload: &[u8],
    ) -> ironrdp_pdu::PduResult<Vec<ironrdp_dvc::DvcMessage>> {
        Ok(Vec::new())
    }
}

impl<const LOSSY: bool> ironrdp_dvc::DvcClientProcessor for NamedDvc<LOSSY> {}

impl<const LOSSY: bool> ironrdp_core::AsAny for NamedDvc<LOSSY> {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

/// Offers the lossy (UdpFecL) tunnel, as `--enable-lossy-audio` does.
struct LossyOffer;

impl ironrdp_server::MultitransportProvider for LossyOffer {
    fn requested_protocol(&self) -> ironrdp_pdu::rdp::multitransport::RequestedProtocol {
        ironrdp_pdu::rdp::multitransport::RequestedProtocol::UdpFecL
    }
}

/// Lossy UDP audio is only heard if the connection's one Soft-Sync request names
/// `AUDIO_PLAYBACK_LOSSY_DVC` for the lossy tunnel. Since v0.10.0's IronRDP update,
/// mstsc answers the UDP offer with `S_OK` on the message channel after the session
/// is up, and macrdp spent the Soft-Sync on an empty request when that answer
/// arrived: the audio channel never moved, and mstsc dropped every wave streamed
/// into the tunnel (silent from v0.10.0 to v0.10.4, found by hand). This drives a
/// real IronRDP client through that order of events: accept the lossy offer, bind
/// the tunnel the way the UDP listener does (taking its cookie from the registry),
/// answer `S_OK` again once the session is running, then let an EGFX event open the
/// Soft-Sync gate.
#[tokio::test]
async fn the_soft_sync_moves_lossy_audio_onto_the_lossy_tunnel() -> anyhow::Result<()> {
    use ironrdp_dvc::pdu::SoftSyncTunnelType;
    use ironrdp_dvc::DrdynvcClient;
    use ironrdp_pdu::gcc::MultiTransportFlags;
    use ironrdp_pdu::mcs::{McsMessage, SendDataRequest};
    use ironrdp_pdu::rdp::headers::{BasicSecurityHeader, BasicSecurityHeaderFlags};
    use ironrdp_pdu::rdp::multitransport::MultitransportResponsePdu;
    use ironrdp_pdu::x224::X224;
    use ironrdp_tokio::FramedWrite as _;

    init_tracing();
    let registry = ironrdp_server::CookieRegistry::new();
    let mut server =
        build_test_server_full(3389, 1024, 768, false, None, crate::bitmap_codecs(), true);
    server.set_multitransport_provider(Some(Box::new(LossyOffer)));
    server.set_multitransport_cookie_registry(Some(registry.clone()));
    server.set_multitransport_lossy_audio_formats(Some(vec![ironrdp_rdpsnd::pdu::AudioFormat {
        format: ironrdp_rdpsnd::pdu::WaveFormat::PCM,
        n_channels: 2,
        n_samples_per_sec: 44_100,
        n_avg_bytes_per_sec: 176_400,
        n_block_align: 4,
        bits_per_sample: 16,
        data: None,
    }]));
    let events = server.event_sender().clone();

    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let server_task = tokio::task::spawn_local(async move {
                let _ = server.run_connection(server_io).await;
            });
            // Every 100 ms, the event that EGFX traffic raises. The gate retries
            // until the lossy channel is open, and sends the Soft-Sync only once.
            let egfx_ticks = tokio::task::spawn_local(async move {
                loop {
                    let _ = events.send(ironrdp_server::ServerEvent::Egfx(
                        ironrdp_server::EgfxServerMessage::SendMessages {
                            messages: Vec::new(),
                        },
                    ));
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            });

            let mut config = client_config(1024, 768);
            config.multitransport_flags = Some(
                MultiTransportFlags::TRANSPORT_TYPE_UDP_FECR
                    | MultiTransportFlags::TRANSPORT_TYPE_UDP_FECL
                    | MultiTransportFlags::SOFT_SYNC_TCP_TO_UDP,
            );
            let mut drdynvc = DrdynvcClient::new()
                .with_dynamic_channel(NamedDvc::<false>)
                .with_dynamic_channel(NamedDvc::<true>);
            drdynvc.enable_soft_sync_tunnel(SoftSyncTunnelType::LOSSY_UDP);
            let mut connector =
                ClientConnector::new(config, SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
                    .with_static_channel(drdynvc);

            let mut framed = TokioFramed::new(client_io);
            let should_upgrade = ironrdp_tokio::connect_begin(&mut framed, &mut connector).await?;
            let initial = framed.into_inner_no_leftover();
            let mut tls_cfg = rustls::ClientConfig::builder()
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(NoCertVerify))
                .with_no_client_auth();
            tls_cfg.resumption = rustls::client::Resumption::disabled();
            let tls_stream = TlsConnector::from(Arc::new(tls_cfg))
                .connect(
                    rustls::pki_types::ServerName::try_from("localhost")?.to_owned(),
                    initial,
                )
                .await?;
            let upgraded = ironrdp_tokio::mark_as_upgraded(should_upgrade, &mut connector);
            let mut framed = TokioFramed::new(tls_stream);

            let offered = std::rc::Rc::new(std::cell::Cell::new(None::<u32>));
            let seen = std::rc::Rc::clone(&offered);
            let bind = registry.clone();
            let result = ironrdp_tokio::connect_finalize_with_multitransport(
                upgraded,
                connector,
                &mut framed,
                &mut NoNetwork,
                "localhost".into(),
                Vec::new(),
                None,
                async |request: ironrdp_pdu::rdp::multitransport::MultitransportRequestPdu,
                       _soft_sync| {
                    seen.set(Some(request.request_id));
                    // What the UDP listener does when the client's tunnel arrives.
                    assert!(
                        bind.take(&request.security_cookie).is_some(),
                        "the offer's cookie was not registered with the listener"
                    );
                    Ok(ironrdp_connector::MultitransportResult::Success)
                },
            )
            .await?
            .into_connected()?;
            let request_id = offered
                .get()
                .ok_or_else(|| anyhow::anyhow!("the server never offered the lossy tunnel"))?;
            let message_channel_id = result
                .message_channel_id
                .ok_or_else(|| anyhow::anyhow!("no MCS message channel was negotiated"))?;
            let user_channel_id = result.user_channel_id;
            let mut channels = result.static_channels;
            let drdynvc_id = channels
                .get_channel_id_by_type::<DrdynvcClient>()
                .ok_or_else(|| anyhow::anyhow!("no DRDYNVC channel"))?;

            // mstsc's order: S_OK on the message channel once the session is running.
            let response = MultitransportResponsePdu {
                security_header: BasicSecurityHeader {
                    flags: BasicSecurityHeaderFlags::TRANSPORT_RSP,
                },
                request_id,
                hr_response: MultitransportResponsePdu::S_OK,
            };
            let late_ok = ironrdp_core::encode_vec(&X224(SendDataRequest {
                initiator_id: user_channel_id,
                channel_id: message_channel_id,
                user_data: ironrdp_core::encode_vec(&response)?.into(),
            }))?;
            framed.write_all(&late_ok).await?;

            // Pump DRDYNVC until the client has processed the Soft-Sync request.
            let pumped = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let (_action, frame) = framed.read_pdu().await?;
                    let Ok(X224(McsMessage::SendDataIndication(data))) =
                        ironrdp_core::decode::<X224<McsMessage<'_>>>(&frame)
                    else {
                        continue;
                    };
                    if data.channel_id != drdynvc_id {
                        continue;
                    }
                    let svc = channels
                        .get_by_channel_id_mut(drdynvc_id)
                        .ok_or_else(|| anyhow::anyhow!("DRDYNVC disappeared"))?;
                    let replies = svc.process(&data.user_data)?;
                    if !replies.is_empty() {
                        let bytes = ironrdp_svc::client_encode_svc_messages(
                            replies,
                            drdynvc_id,
                            user_channel_id,
                        )?;
                        framed.write_all(&bytes).await?;
                    }
                    let client = svc
                        .channel_processor_downcast_ref::<DrdynvcClient>()
                        .ok_or_else(|| anyhow::anyhow!("DRDYNVC is not the client processor"))?;
                    if client.soft_sync_complete() {
                        let lossy = client.get_dvc::<NamedDvc<true>>().map(|c| c.channel_id());
                        return anyhow::Ok(lossy.and_then(|id| client.tunnel_for_channel(id)));
                    }
                }
            })
            .await
            .map_err(|_| anyhow::anyhow!("the server never sent a Soft-Sync request"))??;

            assert_eq!(
                pumped,
                Some(SoftSyncTunnelType::LOSSY_UDP),
                "the Soft-Sync did not move AUDIO_PLAYBACK_LOSSY_DVC onto the lossy tunnel"
            );

            egfx_ticks.abort();
            server_task.abort();
            anyhow::Ok(())
        })
        .await
}

/// A client-side DVC with the EGFX channel's name, so the server's graphics
/// channel opens. The Soft-Sync gate only needs it open.
struct NamedGfxDvc;

impl ironrdp_dvc::DvcProcessor for NamedGfxDvc {
    fn channel_name(&self) -> &str {
        "Microsoft::Windows::RDS::Graphics"
    }

    fn start(&mut self, _channel_id: u32) -> ironrdp_pdu::PduResult<Vec<ironrdp_dvc::DvcMessage>> {
        Ok(Vec::new())
    }

    fn process(
        &mut self,
        _channel_id: u32,
        _payload: &[u8],
    ) -> ironrdp_pdu::PduResult<Vec<ironrdp_dvc::DvcMessage>> {
        Ok(Vec::new())
    }
}

impl ironrdp_dvc::DvcClientProcessor for NamedGfxDvc {}

impl ironrdp_core::AsAny for NamedGfxDvc {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

/// An EGFX factory whose pipeline does nothing: the server opens the graphics
/// channel, which is all the Soft-Sync gate looks at.
struct NoopGfxFactory;

impl ironrdp_server::ServerEventSender for NoopGfxFactory {
    fn set_sender(
        &mut self,
        _sender: tokio::sync::mpsc::UnboundedSender<ironrdp_server::ServerEvent>,
    ) {
    }
}

impl ironrdp_server::GfxServerFactory for NoopGfxFactory {
    fn build_gfx_handler(
        &self,
        _ctx: ironrdp_server::GfxContext,
    ) -> Box<dyn ironrdp_egfx::server::GraphicsPipelineHandler> {
        struct Noop;
        impl ironrdp_egfx::server::GraphicsPipelineHandler for Noop {
            fn capabilities_advertise(
                &mut self,
                _pdu: &ironrdp_egfx::pdu::CapabilitiesAdvertisePdu,
            ) {
            }
            fn on_ready(&mut self, _negotiated: &ironrdp_egfx::pdu::CapabilitySet) {}
        }
        Box::new(Noop)
    }
}

/// With lossy audio and `--udp-migrate-egfx` both on, a connection gets a second,
/// reliable tunnel for EGFX, and its one Soft-Sync moves lossy audio onto the
/// lossy tunnel and EGFX onto the reliable one. Before, lossy audio took the
/// Soft-Sync and EGFX stayed on TCP. A real IronRDP client accepts both offers,
/// binding each tunnel the way the UDP listener does (taking its cookie).
#[tokio::test]
async fn one_soft_sync_moves_lossy_audio_and_egfx_onto_two_tunnels() -> anyhow::Result<()> {
    use ironrdp_dvc::pdu::SoftSyncTunnelType;
    use ironrdp_dvc::DrdynvcClient;
    use ironrdp_pdu::gcc::MultiTransportFlags;
    use ironrdp_pdu::mcs::{McsMessage, SendDataRequest};
    use ironrdp_pdu::rdp::headers::{BasicSecurityHeader, BasicSecurityHeaderFlags};
    use ironrdp_pdu::rdp::multitransport::{
        MultitransportRequestPdu, MultitransportResponsePdu, RequestedProtocol,
    };
    use ironrdp_pdu::x224::X224;
    use ironrdp_tokio::FramedWrite as _;

    init_tracing();
    let registry = ironrdp_server::CookieRegistry::new();
    let display = TestDisplay {
        size: ServerDesktopSize {
            width: 1024,
            height: 768,
        },
    };
    let mut server = RdpServer::builder()
        .with_addr((Ipv4Addr::LOCALHOST, 3389))
        .with_tls(server_tls_acceptor())
        .with_input_handler(TestInput)
        .with_display_handler(display)
        .with_sound_factory(Some(Box::new(KeepAliveSound { audio_sender: None })))
        .with_bitmap_codecs(crate::bitmap_codecs())
        .with_gfx_factory(Some(Box::new(NoopGfxFactory)))
        .with_connection_policy(ConnectionPolicy::Preempt)
        .build();
    server.set_multitransport_provider(Some(Box::new(LossyOffer)));
    server.set_multitransport_cookie_registry(Some(registry.clone()));
    server.set_migrate_egfx(true);
    server.set_multitransport_lossy_audio_formats(Some(vec![ironrdp_rdpsnd::pdu::AudioFormat {
        format: ironrdp_rdpsnd::pdu::WaveFormat::PCM,
        n_channels: 2,
        n_samples_per_sec: 44_100,
        n_avg_bytes_per_sec: 176_400,
        n_block_align: 4,
        bits_per_sample: 16,
        data: None,
    }]));
    let events = server.event_sender().clone();

    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let server_task = tokio::task::spawn_local(async move {
                let _ = server.run_connection(server_io).await;
            });
            let egfx_ticks = tokio::task::spawn_local(async move {
                loop {
                    let _ = events.send(ironrdp_server::ServerEvent::Egfx(
                        ironrdp_server::EgfxServerMessage::SendMessages {
                            messages: Vec::new(),
                        },
                    ));
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            });

            let mut config = client_config(1024, 768);
            config.multitransport_flags = Some(
                MultiTransportFlags::TRANSPORT_TYPE_UDP_FECR
                    | MultiTransportFlags::TRANSPORT_TYPE_UDP_FECL
                    | MultiTransportFlags::SOFT_SYNC_TCP_TO_UDP,
            );
            // Advertise the graphics pipeline, as a real client with an EGFX
            // channel does: the server only opens EGFX for a client that does.
            config.support_dyn_vc_gfx_protocol = true;
            let mut drdynvc = DrdynvcClient::new()
                .with_dynamic_channel(NamedDvc::<false>)
                .with_dynamic_channel(NamedDvc::<true>)
                .with_dynamic_channel(NamedGfxDvc);
            drdynvc.enable_soft_sync_tunnel(SoftSyncTunnelType::LOSSY_UDP);
            drdynvc.enable_soft_sync_tunnel(SoftSyncTunnelType::RELIABLE_UDP);
            let mut connector =
                ClientConnector::new(config, SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
                    .with_static_channel(drdynvc);

            let mut framed = TokioFramed::new(client_io);
            let should_upgrade = ironrdp_tokio::connect_begin(&mut framed, &mut connector).await?;
            let initial = framed.into_inner_no_leftover();
            let mut tls_cfg = rustls::ClientConfig::builder()
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(NoCertVerify))
                .with_no_client_auth();
            tls_cfg.resumption = rustls::client::Resumption::disabled();
            let tls_stream = TlsConnector::from(Arc::new(tls_cfg))
                .connect(
                    rustls::pki_types::ServerName::try_from("localhost")?.to_owned(),
                    initial,
                )
                .await?;
            let upgraded = ironrdp_tokio::mark_as_upgraded(should_upgrade, &mut connector);
            let mut framed = TokioFramed::new(tls_stream);

            let offered = std::rc::Rc::new(std::cell::Cell::new(None::<u32>));
            let seen = std::rc::Rc::clone(&offered);
            let bind = registry.clone();
            let result = ironrdp_tokio::connect_finalize_with_multitransport(
                upgraded,
                connector,
                &mut framed,
                &mut NoNetwork,
                "localhost".into(),
                Vec::new(),
                None,
                async |request: MultitransportRequestPdu, _soft_sync| {
                    assert_eq!(request.requested_protocol, RequestedProtocol::UdpFecL);
                    seen.set(Some(request.request_id));
                    assert!(bind.take(&request.security_cookie).is_some());
                    Ok(ironrdp_connector::MultitransportResult::Success)
                },
            )
            .await?
            .into_connected()?;
            let first_request_id = offered
                .get()
                .ok_or_else(|| anyhow::anyhow!("the server never offered the lossy tunnel"))?;
            let message_channel_id = result
                .message_channel_id
                .ok_or_else(|| anyhow::anyhow!("no MCS message channel was negotiated"))?;
            let user_channel_id = result.user_channel_id;
            let mut channels = result.static_channels;
            let drdynvc_id = channels
                .get_channel_id_by_type::<DrdynvcClient>()
                .ok_or_else(|| anyhow::anyhow!("no DRDYNVC channel"))?;

            let s_ok = |request_id: u32| -> anyhow::Result<Vec<u8>> {
                let response = MultitransportResponsePdu {
                    security_header: BasicSecurityHeader {
                        flags: BasicSecurityHeaderFlags::TRANSPORT_RSP,
                    },
                    request_id,
                    hr_response: MultitransportResponsePdu::S_OK,
                };
                Ok(ironrdp_core::encode_vec(&X224(SendDataRequest {
                    initiator_id: user_channel_id,
                    channel_id: message_channel_id,
                    user_data: ironrdp_core::encode_vec(&response)?.into(),
                }))?)
            };
            // mstsc's order: S_OK on the message channel once the session is running.
            framed.write_all(&s_ok(first_request_id)?).await?;

            let mut second_offer = None;
            let tunnels = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let (_action, frame) = framed.read_pdu().await?;
                    let Ok(X224(McsMessage::SendDataIndication(data))) =
                        ironrdp_core::decode::<X224<McsMessage<'_>>>(&frame)
                    else {
                        continue;
                    };
                    if data.channel_id == message_channel_id {
                        // The second offer: accept it and bind its tunnel.
                        if let Ok(request) =
                            ironrdp_core::decode::<MultitransportRequestPdu>(&data.user_data)
                        {
                            assert_eq!(request.requested_protocol, RequestedProtocol::UdpFecR);
                            assert!(registry.take(&request.security_cookie).is_some());
                            second_offer = Some(request.request_id);
                            framed.write_all(&s_ok(request.request_id)?).await?;
                        }
                        continue;
                    }
                    if data.channel_id != drdynvc_id {
                        continue;
                    }
                    let svc = channels
                        .get_by_channel_id_mut(drdynvc_id)
                        .ok_or_else(|| anyhow::anyhow!("DRDYNVC disappeared"))?;
                    let replies = svc.process(&data.user_data)?;
                    if !replies.is_empty() {
                        let bytes = ironrdp_svc::client_encode_svc_messages(
                            replies,
                            drdynvc_id,
                            user_channel_id,
                        )?;
                        framed.write_all(&bytes).await?;
                    }
                    let client = svc
                        .channel_processor_downcast_ref::<DrdynvcClient>()
                        .ok_or_else(|| anyhow::anyhow!("DRDYNVC is not the client processor"))?;
                    if client.soft_sync_complete() {
                        let tunnel =
                            |id: Option<u32>| id.and_then(|id| client.tunnel_for_channel(id));
                        return anyhow::Ok((
                            tunnel(client.get_dvc::<NamedDvc<true>>().map(|c| c.channel_id())),
                            tunnel(client.get_dvc::<NamedGfxDvc>().map(|c| c.channel_id())),
                        ));
                    }
                }
            })
            .await
            .map_err(|_| anyhow::anyhow!("the server never sent a Soft-Sync request"))??;

            assert!(
                second_offer.is_some(),
                "the server never offered the second tunnel"
            );
            assert_eq!(
                tunnels,
                (
                    Some(SoftSyncTunnelType::LOSSY_UDP),
                    Some(SoftSyncTunnelType::RELIABLE_UDP)
                ),
                "lossy audio should be on the lossy tunnel and EGFX on the reliable one"
            );

            egfx_ticks.abort();
            server_task.abort();
            anyhow::Ok(())
        })
        .await
}

/// Network auto-detect (on by default): with IronRDP's auto-detect enabled and macrdp's
/// ticker running, a client that opened the MCS message channel receives RTT
/// Measure Requests on it. Nothing else in macrdp sends auto-detect PDUs, so
/// without the ticker (or without `enable_autodetect`) none ever arrive.
#[tokio::test]
async fn network_autodetect_sends_rtt_probes_on_the_message_channel() -> anyhow::Result<()> {
    use ironrdp_pdu::mcs::McsMessage;
    use ironrdp_pdu::rdp::autodetect::{AutoDetectReqPdu, AutoDetectRequest};
    use ironrdp_pdu::x224::X224;

    init_tracing();
    let mut server =
        build_test_server_full(3389, 1024, 768, false, None, crate::bitmap_codecs(), true);
    server.enable_autodetect();
    let ticker = crate::spawn_autodetect_ticker(
        server.event_sender().clone(),
        std::time::Duration::from_millis(100),
    );

    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
    let local = tokio::task::LocalSet::new();
    let outcome = local
        .run_until(async move {
            let server_task = tokio::task::spawn_local(async move {
                let _ = server.run_connection(server_io).await;
            });

            let mut connector = ClientConnector::new(
                client_config(1024, 768),
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            );
            let mut framed = TokioFramed::new(client_io);
            let should_upgrade = ironrdp_tokio::connect_begin(&mut framed, &mut connector).await?;
            let initial = framed.into_inner_no_leftover();
            let mut tls_cfg = rustls::ClientConfig::builder()
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(NoCertVerify))
                .with_no_client_auth();
            tls_cfg.resumption = rustls::client::Resumption::disabled();
            let tls_stream = TlsConnector::from(Arc::new(tls_cfg))
                .connect(
                    rustls::pki_types::ServerName::try_from("localhost")?.to_owned(),
                    initial,
                )
                .await?;
            let upgraded = ironrdp_tokio::mark_as_upgraded(should_upgrade, &mut connector);
            let mut framed = TokioFramed::new(tls_stream);
            let result = ironrdp_tokio::connect_finalize(
                upgraded,
                connector,
                &mut framed,
                &mut NoNetwork,
                "localhost".into(),
                Vec::new(),
                None,
            )
            .await?
            .into_connected()?;
            let message_channel_id = result
                .message_channel_id
                .ok_or_else(|| anyhow::anyhow!("no MCS message channel was negotiated"))?;

            let probe = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let (_action, frame) = framed.read_pdu().await?;
                    let Ok(X224(McsMessage::SendDataIndication(data))) =
                        ironrdp_core::decode::<X224<McsMessage<'_>>>(&frame)
                    else {
                        continue;
                    };
                    if data.channel_id != message_channel_id {
                        continue;
                    }
                    if let Ok(pdu) =
                        ironrdp_core::decode::<AutoDetectReqPdu>(data.user_data.as_ref())
                    {
                        if matches!(pdu.request, AutoDetectRequest::RttRequest { .. }) {
                            return anyhow::Ok(());
                        }
                    }
                }
            })
            .await;

            server_task.abort();
            anyhow::Ok(probe)
        })
        .await;
    ticker.abort();
    outcome?.map_err(|_| {
        anyhow::anyhow!("no RTT Measure Request reached the client's message channel")
    })?
}

/// Network auto-detect with the connect-time measurement (#235): the
/// bandwidth a client reports for the connect-time burst is what the server's
/// later Network Characteristics Results carry. This client answers RTT probes
/// after the logon but never a continuous bandwidth measurement, so a result
/// with a bandwidth can only come from the connect-time one; IronRDP's own
/// auto-detect alone sends no result until a continuous measurement completes.
///
/// macrdp leaves the connect-time phase off (it delays the first picture;
/// clintcan/IronRDP#13), and the figure then comes from the first large
/// graphics write, which the fork's own tests cover. This test turns the phase
/// on, so the opt-in path keeps working.
#[tokio::test]
async fn network_autodetect_reports_the_connect_time_bandwidth() -> anyhow::Result<()> {
    use ironrdp_pdu::mcs::{McsMessage, SendDataRequest};
    use ironrdp_pdu::rdp::autodetect::{
        AutoDetectReqPdu, AutoDetectRequest, AutoDetectResponse, AutoDetectRspPdu,
    };
    use ironrdp_pdu::x224::X224;
    use ironrdp_tokio::FramedWrite as _;

    init_tracing();
    let mut server =
        build_test_server_full(3389, 1024, 768, false, None, crate::bitmap_codecs(), true);
    server.enable_autodetect();
    server.enable_connect_time_autodetect();
    let ticker = crate::spawn_autodetect_ticker(
        server.event_sender().clone(),
        std::time::Duration::from_millis(100),
    );

    let (client_io, server_io) = tokio::io::duplex(1024 * 1024);
    let local = tokio::task::LocalSet::new();
    let outcome = local
        .run_until(async move {
            let server_task = tokio::task::spawn_local(async move {
                let _ = server.run_connection(server_io).await;
            });

            let mut connector = ClientConnector::new(
                client_config(1024, 768),
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            );
            let mut framed = TokioFramed::new(client_io);
            let should_upgrade = ironrdp_tokio::connect_begin(&mut framed, &mut connector).await?;
            let initial = framed.into_inner_no_leftover();
            let mut tls_cfg = rustls::ClientConfig::builder()
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(NoCertVerify))
                .with_no_client_auth();
            tls_cfg.resumption = rustls::client::Resumption::disabled();
            let tls_stream = TlsConnector::from(Arc::new(tls_cfg))
                .connect(
                    rustls::pki_types::ServerName::try_from("localhost")?.to_owned(),
                    initial,
                )
                .await?;
            let upgraded = ironrdp_tokio::mark_as_upgraded(should_upgrade, &mut connector);
            let mut framed = TokioFramed::new(tls_stream);
            let result = ironrdp_tokio::connect_finalize(
                upgraded,
                connector,
                &mut framed,
                &mut NoNetwork,
                "localhost".into(),
                Vec::new(),
                None,
            )
            .await?
            .into_connected()?;
            let channel = result
                .message_channel_id
                .ok_or_else(|| anyhow::anyhow!("no MCS message channel was negotiated"))?;
            let user = result.user_channel_id;

            let reported = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let (_action, frame) = framed.read_pdu().await?;
                    let Ok(X224(McsMessage::SendDataIndication(data))) =
                        ironrdp_core::decode::<X224<McsMessage<'_>>>(&frame)
                    else {
                        continue;
                    };
                    if data.channel_id != channel {
                        continue;
                    }
                    let Ok(pdu) = ironrdp_core::decode::<AutoDetectReqPdu>(data.user_data.as_ref())
                    else {
                        continue;
                    };
                    match pdu.request {
                        // Answer RTT probes, so results keep coming.
                        AutoDetectRequest::RttRequest {
                            sequence_number, ..
                        } => {
                            let response = AutoDetectRspPdu::new(AutoDetectResponse::RttResponse {
                                sequence_number,
                            });
                            let bytes = ironrdp_core::encode_vec(&X224(SendDataRequest {
                                initiator_id: user,
                                channel_id: channel,
                                user_data: ironrdp_core::encode_vec(&response)?.into(),
                            }))?;
                            framed.write_all(&bytes).await?;
                        }
                        AutoDetectRequest::NetworkCharacteristicsResult {
                            bandwidth_kbps, ..
                        } => {
                            return anyhow::Ok(bandwidth_kbps);
                        }
                        // A continuous bandwidth Start/Stop: deliberately never answered.
                        _ => {}
                    }
                }
            })
            .await;

            server_task.abort();
            anyhow::Ok(reported)
        })
        .await;
    ticker.abort();
    let bandwidth = outcome?
        .map_err(|_| anyhow::anyhow!("no Network Characteristics Result reached the client"))??;
    assert!(
        bandwidth.is_some_and(|kbps| kbps > 0),
        "the result carried no connect-time bandwidth: {bandwidth:?}"
    );
    Ok(())
}

/// Regression test for `picky-asn1-der` < 0.5.8 (Devolutions/picky-rs#592):
/// RFC 4178 clients (such as Motty) omit optional `negState` `[0]` in SPNEGO
/// `NegTokenResp` when sending NTLM Authenticate. Before `picky-asn1-der 0.5.8`,
/// the failed `Optional<ExplicitContextTag0<Asn1RawDer>>` left `raw_der = true`,
/// causing `responseToken` `[2]` to retain its outer `OCTET STRING` header
/// (`0x04 <len>`) so `sspi::ntlm` rejected it with
/// `"Read NTLM signature is invalid: [4, ...]"`.
#[test]
fn spnego_neg_token_resp_without_neg_state_unwraps_ntlm_token() {
    use ironrdp_connector::sspi::ntlm::NtlmConfig;
    use ironrdp_connector::sspi::{
        BufferType, CredentialUse, DataRepresentation, ErrorKind, Negotiate, NegotiateConfig,
        SecurityBuffer, SecurityStatus, ServerRequestFlags, Sspi,
    };

    fn der_wrap(tag: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        let len = payload.len();
        if len < 0x80 {
            out.push(len as u8);
        } else if len < 0x100 {
            out.push(0x81);
            out.push(len as u8);
        } else {
            out.push(0x82);
            out.push((len >> 8) as u8);
            out.push((len & 0xFF) as u8);
        }
        out.extend_from_slice(payload);
        out
    }

    let mut server = Negotiate::new_server(
        NegotiateConfig::new(
            Box::new(NtlmConfig::new("TESTHOST".to_owned())),
            None,
            "TESTHOST".to_owned(),
        ),
        Vec::new(),
    )
    .expect("create Negotiate server");

    let mut creds = server
        .acquire_credentials_handle()
        .with_credential_use(CredentialUse::Inbound)
        .execute(&mut server)
        .expect("acquire inbound credentials")
        .credentials_handle;

    // Minimal valid NTLM NEGOTIATE_MESSAGE (Type 1, 32 bytes).
    let mut ntlm_neg = vec![0u8; 32];
    ntlm_neg[..8].copy_from_slice(b"NTLMSSP\0");
    ntlm_neg[8..12].copy_from_slice(&1u32.to_le_bytes());
    // NTLMSSP_NEGOTIATE_UNICODE | NTLMSSP_REQUEST_TARGET | NTLMSSP_NEGOTIATE_NTLM | NTLMSSP_NEGOTIATE_EXTENDED_SESSIONSECURITY
    ntlm_neg[12..16].copy_from_slice(&0x0008_0205u32.to_le_bytes());

    // SPNEGO NegTokenInit: Application[0] { OID(SPNEGO), [0] SEQUENCE { [0] SEQUENCE { OID(NTLMSSP) }, [2] OCTET STRING(ntlm_neg) } }
    let oid_spnego = [0x06, 0x06, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x02];
    let oid_ntlm = [
        0x06, 0x0a, 0x2b, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x02, 0x0a,
    ];
    let mech_types = der_wrap(0xa0, &der_wrap(0x30, &oid_ntlm));
    let mech_token = der_wrap(0xa2, &der_wrap(0x04, &ntlm_neg));
    let mut init_body = Vec::new();
    init_body.extend_from_slice(&mech_types);
    init_body.extend_from_slice(&mech_token);
    let neg_token_init = der_wrap(0xa0, &der_wrap(0x30, &init_body));
    let mut gss_init = Vec::new();
    gss_init.extend_from_slice(&oid_spnego);
    gss_init.extend_from_slice(&neg_token_init);
    let step1_token = der_wrap(0x60, &gss_init);

    let mut in1 = [SecurityBuffer::new(step1_token, BufferType::Token)];
    let mut out1 = [SecurityBuffer::new(Vec::new(), BufferType::Token)];
    let res1 = server
        .accept_security_context()
        .with_credentials_handle(&mut creds)
        .with_context_requirements(ServerRequestFlags::empty())
        .with_target_data_representation(DataRepresentation::Native)
        .with_input(&mut in1)
        .with_output(&mut out1)
        .execute(&mut server)
        .expect("step 1 NegTokenInit")
        .resolve_to_result()
        .expect("step 1 result");
    assert_eq!(res1.status, SecurityStatus::ContinueNeeded);

    // Step 2: RFC 4178 NegTokenResp omitting optional negState [0] and supportedMech [1],
    // carrying an NTLMSSP-prefixed Authenticate payload in [2] OCTET STRING.
    let mut fake_auth = vec![0u8; 64];
    fake_auth[..8].copy_from_slice(b"NTLMSSP\0");
    fake_auth[8..12].copy_from_slice(&3u32.to_le_bytes()); // Type 3 (AUTHENTICATE_MESSAGE)
    let resp_token = der_wrap(0xa2, &der_wrap(0x04, &fake_auth));
    let step2_token = der_wrap(0xa1, &der_wrap(0x30, &resp_token));

    let mut in2 = [SecurityBuffer::new(step2_token, BufferType::Token)];
    let mut out2 = [SecurityBuffer::new(Vec::new(), BufferType::Token)];
    let res2 = server
        .accept_security_context()
        .with_credentials_handle(&mut creds)
        .with_context_requirements(ServerRequestFlags::empty())
        .with_target_data_representation(DataRepresentation::Native)
        .with_input(&mut in2)
        .with_output(&mut out2)
        .execute(&mut server)
        .and_then(|mut g| g.resolve_to_result());

    // With picky-asn1-der >= 0.5.8, SPNEGO strips the OCTET STRING header so
    // sspi::ntlm parses the NTLMSSP Type 3 header and reaches Authenticate field
    // validation (failing on the empty NtChallengeResponse rather than an
    // invalid NTLM signature starting with 0x04).
    let err = res2.expect_err("empty NTLM Authenticate fields should be rejected");
    assert_eq!(
        err.error_type,
        ErrorKind::InvalidToken,
        "unexpected error: {err:?}"
    );
    assert_eq!(
        err.description, "NtChallengeResponse cannot be empty",
        "unexpected NTLM failure (before 0.5.8 this was 'Read NTLM signature is invalid'): {err:?}"
    );
}

// ---- regression tests for the 2026-12 IronRDP rebase ---------------------------
//
// The rebase onto upstream fc998f1c brought upstream changes to the paths below
// (#2610 audio over AUDIO_PLAYBACK_DVC, #2452 EGFX only for a client that
// advertises it, #2590 the EGFX decline hook). These drive them with a real
// IronRDP client, the way the URBDRC handshake test guards USB.

/// Reads server PDUs and hands each one on a joined static channel to that
/// channel's client processor, writing its replies, until `done` holds.
/// Fails after `limit`.
async fn pump_until<S>(
    framed: &mut TokioFramed<S>,
    channels: &mut ironrdp_svc::StaticChannelSet,
    user_channel_id: u16,
    limit: std::time::Duration,
    mut done: impl FnMut() -> bool,
    what: &str,
) -> anyhow::Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + Sync,
{
    use ironrdp_pdu::mcs::McsMessage;
    use ironrdp_pdu::x224::X224;
    use ironrdp_tokio::FramedWrite as _;

    tokio::time::timeout(limit, async {
        loop {
            if done() {
                return anyhow::Ok(());
            }
            let (_action, frame) = framed.read_pdu().await?;
            let Ok(X224(McsMessage::SendDataIndication(data))) =
                ironrdp_core::decode::<X224<McsMessage<'_>>>(&frame)
            else {
                continue;
            };
            let Some(svc) = channels.get_by_channel_id_mut(data.channel_id) else {
                continue;
            };
            let replies = svc.process(&data.user_data)?;
            if !replies.is_empty() {
                let bytes = ironrdp_svc::client_encode_svc_messages(
                    replies,
                    data.channel_id,
                    user_channel_id,
                )?;
                framed.write_all(&bytes).await?;
            }
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("timed out waiting for {what}"))?
}

fn pcm_44k_stereo() -> ironrdp_rdpsnd::pdu::AudioFormat {
    ironrdp_rdpsnd::pdu::AudioFormat {
        format: ironrdp_rdpsnd::pdu::WaveFormat::PCM,
        n_channels: 2,
        n_samples_per_sec: 44_100,
        n_avg_bytes_per_sec: 176_400,
        n_block_align: 4,
        bits_per_sample: 16,
        data: None,
    }
}

/// A sound factory with one PCM format that hands the test macrdp's audio
/// sender (the dedicated wave channel of divergence (2)), as `audio.rs` does.
struct SharedSenderSound(
    Arc<std::sync::Mutex<Option<tokio::sync::mpsc::Sender<ironrdp_server::AudioWave>>>>,
);
impl ironrdp_server::ServerEventSender for SharedSenderSound {
    fn set_sender(
        &mut self,
        _sender: tokio::sync::mpsc::UnboundedSender<ironrdp_server::ServerEvent>,
    ) {
    }
}
impl ironrdp_server::SoundServerFactory for SharedSenderSound {
    fn build_backend(&self) -> Box<dyn ironrdp_server::RdpsndServerHandler> {
        #[derive(Debug)]
        struct Pcm(Vec<ironrdp_rdpsnd::pdu::AudioFormat>);
        impl ironrdp_server::RdpsndServerHandler for Pcm {
            fn get_formats(&self) -> &[ironrdp_rdpsnd::pdu::AudioFormat] {
                &self.0
            }
            fn choose_format<'a>(
                &mut self,
                common: &'a [ironrdp_rdpsnd::server::NegotiatedFormat],
            ) -> Option<&'a ironrdp_rdpsnd::server::NegotiatedFormat> {
                common.first()
            }
            fn start(
                &mut self,
                _format: &ironrdp_rdpsnd::server::NegotiatedFormat,
            ) -> Result<(), Box<dyn ironrdp_rdpsnd::server::RdpsndError>> {
                Ok(())
            }
            fn stop(&mut self) {}
        }
        Box::new(Pcm(vec![pcm_44k_stereo()]))
    }
    fn set_audio_sender(
        &mut self,
        audio_sender: tokio::sync::mpsc::Sender<ironrdp_server::AudioWave>,
    ) {
        *self.0.lock().unwrap() = Some(audio_sender);
    }
}

/// A client audio handler that keeps every wave it is given.
#[derive(Debug)]
struct RecordingAudio {
    formats: Vec<ironrdp_rdpsnd::pdu::AudioFormat>,
    waves: Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
}
impl ironrdp_rdpsnd::client::RdpsndClientHandler for RecordingAudio {
    fn get_formats(&self) -> &[ironrdp_rdpsnd::pdu::AudioFormat] {
        &self.formats
    }
    fn wave(
        &mut self,
        _format: &ironrdp_rdpsnd::pdu::AudioFormat,
        _ts: u32,
        data: std::borrow::Cow<'_, [u8]>,
    ) {
        self.waves.lock().unwrap().push(data.into_owned());
    }
    fn set_volume(&mut self, _volume: ironrdp_rdpsnd::pdu::VolumePdu) {}
    fn set_pitch(&mut self, _pitch: ironrdp_rdpsnd::pdu::PitchPdu) {}
    fn close(&mut self) {}
}

/// Audio reaches a client over the static RDPSND channel. macrdp keeps audio on
/// the static channel (its lag model and the lossy-UDP flow are built around
/// it); upstream #2610 added an AUDIO_PLAYBACK_DVC transport and changed how the
/// static channel starts, so this guards that macrdp's waves still play.
#[tokio::test]
async fn audio_waves_reach_the_client_over_the_static_channel() -> anyhow::Result<()> {
    init_tracing();
    let sender = Arc::new(std::sync::Mutex::new(None));
    let mut server = RdpServer::builder()
        .with_addr((Ipv4Addr::LOCALHOST, 3389))
        .with_tls(server_tls_acceptor())
        .with_input_handler(TestInput)
        .with_display_handler(TestDisplay {
            size: ServerDesktopSize {
                width: 1024,
                height: 768,
            },
        })
        .with_sound_factory(Some(Box::new(SharedSenderSound(Arc::clone(&sender)))))
        .with_bitmap_codecs(crate::bitmap_codecs())
        .build();

    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let server_task = tokio::task::spawn_local(async move {
                let _ = server.run_connection(server_io).await;
            });
            // Send a wave every 50 ms once the backend has its sender; waves
            // before the client has negotiated a format are dropped.
            let feeder_sender = Arc::clone(&sender);
            let feeder = tokio::task::spawn_local(async move {
                let wave = vec![7u8; 3528]; // 20 ms of 44.1 kHz 16-bit stereo
                for ts in 0u32.. {
                    let tx = feeder_sender.lock().unwrap().clone();
                    if let Some(tx) = tx {
                        let _ = tx.try_send((wave.clone(), ts * 20, None));
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            });

            let waves = Arc::new(std::sync::Mutex::new(Vec::new()));
            let mut config = client_config(1024, 768);
            config.audio_playback_mode = Some(ironrdp_connector::AudioPlaybackMode::Client);
            let handler = RecordingAudio {
                formats: vec![pcm_44k_stereo()],
                waves: Arc::clone(&waves),
            };
            let (result, mut framed) = connect_client_with_setup(client_io, config, |c| {
                c.with_static_channel(ironrdp_rdpsnd::client::Rdpsnd::new(Box::new(handler)))
            })
            .await?;
            let mut channels = result.static_channels;
            let seen = Arc::clone(&waves);
            pump_until(
                &mut framed,
                &mut channels,
                result.user_channel_id,
                std::time::Duration::from_secs(10),
                || !seen.lock().unwrap().is_empty(),
                "a wave on the static RDPSND channel",
            )
            .await?;
            assert!(
                waves.lock().unwrap()[0].iter().all(|&b| b == 7),
                "the client got a wave, but not the one the server sent"
            );

            feeder.abort();
            server_task.abort();
            anyhow::Ok(())
        })
        .await
}

/// A client graphics handler that records the capability set the server
/// confirms.
#[derive(Clone, Default)]
struct ConfirmedCaps(Arc<std::sync::Mutex<Option<ironrdp_egfx::pdu::CapabilitySet>>>);
impl ironrdp_egfx::client::GraphicsPipelineHandler for ConfirmedCaps {
    fn on_capabilities_confirmed(&mut self, caps: &ironrdp_egfx::pdu::CapabilitySet) {
        *self.0.lock().unwrap() = Some(caps.clone());
    }
}

/// An H.264 decoder that is never asked to decode: it only makes the client
/// advertise AVC capability sets.
struct NeverDecodes;
impl ironrdp_egfx::decode::H264Decoder for NeverDecodes {
    fn decode(
        &mut self,
        _data: &[u8],
    ) -> ironrdp_egfx::decode::DecoderResult<ironrdp_egfx::decode::DecodedFrame> {
        Err(ironrdp_egfx::decode::DecoderError::msg("test decoder"))
    }
}

/// Connects a client with a graphics pipeline (advertising it, as real clients
/// do) to a server running macrdp's H.264 handler, and pumps the session for up
/// to `limit` or until the server confirms the client's capabilities. Returns
/// the confirmed set, whether macrdp's pipeline is ready, and whether the
/// server is still serving the connection.
#[cfg(target_os = "macos")] // crate::h264 is macOS-only
async fn egfx_session(
    decoder: Option<Box<dyn ironrdp_egfx::decode::H264Decoder>>,
    limit: std::time::Duration,
) -> anyhow::Result<(Option<ironrdp_egfx::pdu::CapabilitySet>, bool, bool)> {
    use ironrdp_dvc::DrdynvcClient;

    init_tracing();
    let gfx = test_gfx();
    let mut server = build_test_server_with_gfx(0, gfx.clone());
    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let server_task = tokio::task::spawn_local(async move {
                let _ = server.run_connection(server_io).await;
            });
            let confirmed = ConfirmedCaps::default();
            let mut config = client_config(1024, 768);
            config.support_dyn_vc_gfx_protocol = true;
            let gfx_client = ironrdp_egfx::client::GraphicsPipelineClient::new(
                Box::new(confirmed.clone()),
                decoder,
            );
            let (result, mut framed) = connect_client_with_setup(client_io, config, |c| {
                c.with_static_channel(DrdynvcClient::new().with_dynamic_channel(gfx_client))
            })
            .await?;
            let mut channels = result.static_channels;
            let seen = confirmed.clone();
            // A timeout is the expected outcome when nothing gets confirmed.
            let _ = pump_until(
                &mut framed,
                &mut channels,
                result.user_channel_id,
                limit,
                || seen.0.lock().unwrap().is_some(),
                "the server's CapabilitiesConfirm",
            )
            .await;
            let caps = confirmed.0.lock().unwrap().clone();
            let ready = gfx.pipeline_ready();
            let still_served = !server_task.is_finished();
            server_task.abort();
            anyhow::Ok((caps, ready, still_served))
        })
        .await
}

/// A client that advertises the graphics pipeline with AVC gets it: the server
/// confirms a capability set and macrdp's H.264 pipeline becomes ready. Guards
/// upstream's rule that EGFX opens only for a client that advertises it
/// (#2452), and macrdp's use of the decline hook (#2590) not declining an AVC
/// client.
#[cfg(target_os = "macos")] // crate::h264 is macOS-only
#[tokio::test]
async fn an_avc_client_gets_the_graphics_pipeline() -> anyhow::Result<()> {
    let (caps, ready, still_served) = egfx_session(
        Some(Box::new(NeverDecodes)),
        std::time::Duration::from_secs(10),
    )
    .await?;
    assert!(
        caps.is_some(),
        "the server never confirmed the client's capabilities"
    );
    assert!(ready, "macrdp's H.264 pipeline did not become ready");
    assert!(still_served);
    Ok(())
}

/// A client whose graphics pipeline can't decode AVC (Windows App for Android
/// advertises AVC_DISABLED on every set) is declined at the channel level: no
/// CapabilitiesConfirm, the H.264 pipeline stays off, and the connection stays
/// up on bitmap updates. Confirming and then sending bitmaps made Android
/// disconnect about 2 s in.
#[cfg(target_os = "macos")] // crate::h264 is macOS-only
#[tokio::test]
async fn a_client_without_avc_is_declined_and_stays_connected() -> anyhow::Result<()> {
    let (caps, ready, still_served) = egfx_session(None, std::time::Duration::from_secs(3)).await?;
    assert!(
        caps.is_none(),
        "the server confirmed a client that can't decode AVC"
    );
    assert!(!ready);
    assert!(still_served, "the declined client's connection ended");
    Ok(())
}

/// `--mic-on-demand` (#453) against a real IronRDP client carrying upstream's
/// MS-RDPEAI client: the client's microphone opens only when an app records
/// from the device, closes `IDLE_GRACE` after it stops, and opens again on the
/// next recording. Core Audio is replaced by a switch and the virtual mic's feed
/// by a recorder (the real one is system-wide).
#[tokio::test]
async fn the_microphone_opens_only_while_an_app_records() -> anyhow::Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;

    use ironrdp_dvc::DrdynvcClient;
    use ironrdp_pdu::mcs::McsMessage;
    use ironrdp_pdu::x224::X224;
    use ironrdp_rdpeai::client::{AudioPacketSink, RdpeaiCaptureHandler, RdpeaiClient};
    use ironrdp_rdpsnd::pdu::{AudioFormat, WaveFormat};
    use ironrdp_tokio::FramedWrite as _;

    use crate::audin::on_demand::MicOnDemand;
    use crate::on_demand::IDLE_GRACE;

    /// What the client's capture device was asked to do, in order.
    type Calls = Arc<Mutex<Vec<&'static str>>>;

    struct Capture {
        formats: Vec<AudioFormat>,
        calls: Calls,
    }

    impl RdpeaiCaptureHandler for Capture {
        fn supported_formats(&self) -> &[AudioFormat] {
            &self.formats
        }
        fn open(
            &mut self,
            _c: &AudioFormat,
            _e: &AudioFormat,
            _p: usize,
            _s: AudioPacketSink,
        ) -> i32 {
            self.calls.lock().unwrap().push("open");
            0
        }
        fn set_format(&mut self, _e: &AudioFormat, _p: usize) -> bool {
            true
        }
        fn close(&mut self) {
            self.calls.lock().unwrap().push("close");
        }
    }

    /// The session's feed: counts the formats it was told about.
    struct Feed(Arc<Mutex<u32>>);

    impl ironrdp_server::AudinSampleSink for Feed {
        fn on_format(&mut self, _format: &AudioFormat) {
            *self.0.lock().unwrap() += 1;
        }
        fn on_data(&mut self, _data: &[u8]) {}
    }

    init_tracing();
    let formats_fed = Arc::new(Mutex::new(0u32));
    let feeds_made = Arc::new(Mutex::new(0u32));
    let (fed, made) = (Arc::clone(&formats_fed), Arc::clone(&feeds_made));
    let mic = MicOnDemand::with_feed(Box::new(move || {
        *made.lock().unwrap() += 1;
        Some(Box::new(Feed(Arc::clone(&fed))) as Box<dyn ironrdp_server::AudinSampleSink>)
    }));
    let recording = Arc::new(AtomicBool::new(false));

    let server = RdpServer::builder()
        .with_addr((Ipv4Addr::LOCALHOST, 3389))
        .with_tls(server_tls_acceptor())
        .with_input_handler(TestInput)
        .with_display_handler(TestDisplay {
            size: ServerDesktopSize {
                width: 1024,
                height: 768,
            },
        })
        .with_sound_factory(Some(Box::new(KeepAliveSound { audio_sender: None })))
        .with_bitmap_codecs(crate::bitmap_codecs())
        .with_connection_handler(Some(Box::new(mic.hook())))
        .build();
    let switch = Arc::clone(&recording);
    mic.start_with(
        server.event_sender().clone(),
        Box::new(move || Some(switch.load(Ordering::SeqCst))),
    );

    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let capture = Capture {
        formats: vec![AudioFormat {
            format: WaveFormat::PCM,
            n_channels: 2,
            n_samples_per_sec: 44_100,
            n_avg_bytes_per_sec: 176_400,
            n_block_align: 4,
            bits_per_sample: 16,
            data: None,
        }],
        calls: Arc::clone(&calls),
    };

    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
    let mut server = server;
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let server_task = tokio::task::spawn_local(async move {
                let _ = server.run_connection(server_io).await;
            });

            let drdynvc = DrdynvcClient::new().with_dynamic_channel(RdpeaiClient::new(
                Box::new(capture),
                Box::new(|_, _| Ok(())),
            ));
            let (result, mut framed) =
                connect_client_with_setup(client_io, client_config(1024, 768), |c| {
                    c.with_static_channel(drdynvc)
                })
                .await?;
            let user_channel_id = result.user_channel_id;
            let mut channels = result.static_channels;
            let drdynvc_id = channels
                .get_channel_id_by_type::<DrdynvcClient>()
                .ok_or_else(|| anyhow::anyhow!("no DRDYNVC channel"))?;

            // Pump the client's DRDYNVC until `calls` has `n` entries or `limit` has
            // passed (the latter when checking that nothing happens).
            let mut pump = async |n: usize, limit: Duration| -> anyhow::Result<()> {
                let _ = tokio::time::timeout(limit, async {
                    loop {
                        if calls.lock().unwrap().len() >= n {
                            return Ok::<(), anyhow::Error>(());
                        }
                        let (_action, frame) = framed.read_pdu().await?;
                        let Ok(X224(McsMessage::SendDataIndication(data))) =
                            ironrdp_core::decode::<X224<McsMessage<'_>>>(&frame)
                        else {
                            continue;
                        };
                        if data.channel_id != drdynvc_id {
                            continue;
                        }
                        let svc = channels
                            .get_by_channel_id_mut(drdynvc_id)
                            .ok_or_else(|| anyhow::anyhow!("DRDYNVC disappeared"))?;
                        let replies = svc.process(&data.user_data)?;
                        if !replies.is_empty() {
                            let bytes = ironrdp_svc::client_encode_svc_messages(
                                replies,
                                drdynvc_id,
                                user_channel_id,
                            )?;
                            framed.write_all(&bytes).await?;
                        }
                    }
                })
                .await;
                Ok(())
            };

            // Connected and idle: the feed exists, the microphone stays closed.
            pump(1, Duration::from_secs(2)).await?;
            assert_eq!(
                *feeds_made.lock().unwrap(),
                1,
                "the feed is made when the session starts"
            );
            assert!(
                calls.lock().unwrap().is_empty(),
                "nothing records: the mic must stay closed"
            );

            // An app records: the client opens its microphone.
            recording.store(true, Ordering::SeqCst);
            pump(1, Duration::from_secs(10)).await?;
            assert_eq!(*calls.lock().unwrap(), ["open"]);
            assert_eq!(
                *formats_fed.lock().unwrap(),
                1,
                "the feed got the negotiated format"
            );

            // It stops: the microphone stays open for the grace, then closes.
            recording.store(false, Ordering::SeqCst);
            pump(2, IDLE_GRACE - Duration::from_secs(1)).await?;
            assert_eq!(
                *calls.lock().unwrap(),
                ["open"],
                "closed before the grace ran out"
            );
            pump(2, Duration::from_secs(5)).await?;
            assert_eq!(*calls.lock().unwrap(), ["open", "close"]);

            // The next recording opens it again, on a new channel.
            recording.store(true, Ordering::SeqCst);
            pump(3, Duration::from_secs(10)).await?;
            assert_eq!(*calls.lock().unwrap(), ["open", "close", "open"]);
            assert_eq!(
                *feeds_made.lock().unwrap(),
                1,
                "one feed for the whole session"
            );

            server_task.abort();
            Ok(())
        })
        .await
}

/// `--camera-on-demand` against a real IronRDP client: the camera the client
/// announces gets its channel only while an app watches "macrdp Camera",
/// closed `IDLE_GRACE` after the last one stops, and opened again on the next.
/// The client side is a minimal MS-RDPECAM client (it announces a camera and
/// notes its device channel opening and closing); the extension's count is a
/// switch.
#[tokio::test]
async fn the_camera_opens_only_while_an_app_watches() -> anyhow::Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;

    use ironrdp_core::{Encode, EncodeResult, WriteCursor};
    use ironrdp_dvc::DrdynvcClient;
    use ironrdp_pdu::mcs::McsMessage;
    use ironrdp_pdu::x224::X224;
    use ironrdp_server::{
        CameraDevice, RdCameraServer, RdCameraServerFactory, ServerEvent, ServerEventSender,
    };
    use ironrdp_tokio::FramedWrite as _;

    use crate::camera::on_demand::CameraOnDemand;
    use crate::on_demand::IDLE_GRACE;

    /// Bytes sent as they are.
    struct Raw(Vec<u8>);
    impl Encode for Raw {
        fn encode(&self, dst: &mut WriteCursor<'_>) -> EncodeResult<()> {
            dst.write_slice(&self.0);
            Ok(())
        }
        fn name(&self) -> &'static str {
            "Raw"
        }
        fn size(&self) -> usize {
            self.0.len()
        }
    }
    impl ironrdp_dvc::DvcEncode for Raw {}

    /// The client's enumerator: picks version 2 and announces one camera.
    struct Enumerator;
    impl ironrdp_dvc::DvcProcessor for Enumerator {
        fn channel_name(&self) -> &str {
            "RDCamera_Device_Enumerator"
        }
        fn start(&mut self, _id: u32) -> ironrdp_pdu::PduResult<Vec<ironrdp_dvc::DvcMessage>> {
            let mut added = vec![2u8, 0x05]; // DEVICE_ADDED_NOTIFICATION
            for unit in "Cam".encode_utf16().chain([0]) {
                added.extend_from_slice(&unit.to_le_bytes());
            }
            added.extend_from_slice(b"RDCamera_Device_0\0");
            Ok(vec![
                Box::new(Raw(vec![2, 0x03])), // SELECT_VERSION_REQUEST
                Box::new(Raw(added)),
            ])
        }
        fn process(
            &mut self,
            _id: u32,
            _payload: &[u8],
        ) -> ironrdp_pdu::PduResult<Vec<ironrdp_dvc::DvcMessage>> {
            Ok(Vec::new())
        }
    }
    impl ironrdp_dvc::DvcClientProcessor for Enumerator {}
    impl ironrdp_core::AsAny for Enumerator {
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
        fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
            self
        }
    }

    /// What happened to the camera's device channel on the client, in order.
    type Calls = Arc<Mutex<Vec<&'static str>>>;

    /// The client's device channel: notes its opening and closing.
    struct Device(Calls);
    impl ironrdp_dvc::DvcProcessor for Device {
        fn channel_name(&self) -> &str {
            "RDCamera_Device_0"
        }
        fn start(&mut self, _id: u32) -> ironrdp_pdu::PduResult<Vec<ironrdp_dvc::DvcMessage>> {
            self.0.lock().unwrap().push("open");
            Ok(Vec::new())
        }
        fn process(
            &mut self,
            _id: u32,
            _payload: &[u8],
        ) -> ironrdp_pdu::PduResult<Vec<ironrdp_dvc::DvcMessage>> {
            Ok(Vec::new())
        }
        fn close(&mut self, _id: u32) {
            self.0.lock().unwrap().push("close");
        }
    }
    impl ironrdp_dvc::DvcClientProcessor for Device {}
    impl ironrdp_core::AsAny for Device {
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
        fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
            self
        }
    }

    /// The camera factory as `MacCamera` with on-demand builds it, minus the
    /// extension and the decoder.
    struct Factory {
        sender: Option<tokio::sync::mpsc::UnboundedSender<ServerEvent>>,
        on_demand: CameraOnDemand,
    }
    impl ServerEventSender for Factory {
        fn set_sender(&mut self, sender: tokio::sync::mpsc::UnboundedSender<ServerEvent>) {
            self.sender = Some(sender);
        }
    }
    impl RdCameraServerFactory for Factory {
        fn build_processor(&self) -> RdCameraServer {
            RdCameraServer::with_sender(self.sender.clone())
        }
        fn take_device(&self, device: CameraDevice) -> bool {
            self.on_demand.take(device);
            true
        }
        fn device_removed(&self, channel_name: &str) {
            self.on_demand.removed(channel_name);
        }
    }

    init_tracing();
    let on_demand = CameraOnDemand::new();
    let watching = Arc::new(AtomicBool::new(false));
    let server = RdpServer::builder()
        .with_addr((Ipv4Addr::LOCALHOST, 3389))
        .with_tls(server_tls_acceptor())
        .with_input_handler(TestInput)
        .with_display_handler(TestDisplay {
            size: ServerDesktopSize {
                width: 1024,
                height: 768,
            },
        })
        .with_sound_factory(Some(Box::new(KeepAliveSound { audio_sender: None })))
        .with_bitmap_codecs(crate::bitmap_codecs())
        .with_camera_factory(Some(Box::new(Factory {
            sender: None,
            on_demand: on_demand.clone(),
        })))
        .with_connection_handler(Some(Box::new(on_demand.hook())))
        .build();
    let switch = Arc::clone(&watching);
    on_demand.start_with(
        server.event_sender().clone(),
        Box::new(move || Some(u32::from(switch.load(Ordering::SeqCst)))),
    );

    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
    let mut server = server;
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let server_task = tokio::task::spawn_local(async move {
                let _ = server.run_connection(server_io).await;
            });

            let drdynvc = DrdynvcClient::new()
                .with_dynamic_channel(Enumerator)
                .with_dynamic_channel(Device(Arc::clone(&calls)));
            let (result, mut framed) =
                connect_client_with_setup(client_io, client_config(1024, 768), |c| {
                    c.with_static_channel(drdynvc)
                })
                .await?;
            let user_channel_id = result.user_channel_id;
            let mut channels = result.static_channels;
            let drdynvc_id = channels
                .get_channel_id_by_type::<DrdynvcClient>()
                .ok_or_else(|| anyhow::anyhow!("no DRDYNVC channel"))?;

            // Pump the client's DRDYNVC until `calls` has `n` entries or
            // `limit` has passed (the latter when checking nothing happens).
            let mut pump = async |n: usize, limit: Duration| -> anyhow::Result<()> {
                let _ = tokio::time::timeout(limit, async {
                    loop {
                        if calls.lock().unwrap().len() >= n {
                            return Ok::<(), anyhow::Error>(());
                        }
                        let (_action, frame) = framed.read_pdu().await?;
                        let Ok(X224(McsMessage::SendDataIndication(data))) =
                            ironrdp_core::decode::<X224<McsMessage<'_>>>(&frame)
                        else {
                            continue;
                        };
                        if data.channel_id != drdynvc_id {
                            continue;
                        }
                        let svc = channels
                            .get_by_channel_id_mut(drdynvc_id)
                            .ok_or_else(|| anyhow::anyhow!("DRDYNVC disappeared"))?;
                        let replies = svc.process(&data.user_data)?;
                        if !replies.is_empty() {
                            let bytes = ironrdp_svc::client_encode_svc_messages(
                                replies,
                                drdynvc_id,
                                user_channel_id,
                            )?;
                            framed.write_all(&bytes).await?;
                        }
                    }
                })
                .await;
                Ok(())
            };

            // Connected, camera announced, nobody watching: its channel stays shut.
            pump(1, Duration::from_secs(3)).await?;
            assert!(
                calls.lock().unwrap().is_empty(),
                "nobody watches: the camera channel must stay closed"
            );

            // An app watches: the client's camera channel opens.
            watching.store(true, Ordering::SeqCst);
            pump(1, Duration::from_secs(10)).await?;
            assert_eq!(*calls.lock().unwrap(), ["open"]);

            // It stops: open through the grace, then closed.
            watching.store(false, Ordering::SeqCst);
            pump(2, IDLE_GRACE - Duration::from_secs(1)).await?;
            assert_eq!(
                *calls.lock().unwrap(),
                ["open"],
                "closed before the grace ran out"
            );
            pump(2, Duration::from_secs(5)).await?;
            assert_eq!(*calls.lock().unwrap(), ["open", "close"]);

            // The next app opens it again.
            watching.store(true, Ordering::SeqCst);
            pump(3, Duration::from_secs(10)).await?;
            assert_eq!(*calls.lock().unwrap(), ["open", "close", "open"]);

            server_task.abort();
            Ok(())
        })
        .await
}
