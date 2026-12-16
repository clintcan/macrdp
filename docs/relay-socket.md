# The local relay socket

macrdp normally takes connections on its TCP port. When something on the Mac relays
connections to it instead, such as a reverse proxy, a tunnel's local end or a load balancer,
every session seems to come from the Mac itself (`127.0.0.1`). The login lockout, the rate
limit and the [audit log](audit-log.md) then see one address for everyone: one person
guessing passwords locks everybody out, and the log can't tell clients apart.

The relay socket fixes that. A relay hands each connection to macrdp through a private socket
and puts a [PROXY protocol](https://www.haproxy.org/download/3.0/doc/proxy-protocol.txt)
version 2 header in front of it, naming the client. macrdp treats that address as the
connection's. TLS and NLA still run end to end between the client and macrdp; the relay only
passes the bytes on.

## Turning it on

- In the controller: **Settings → Advanced → Accept connections from a local relay**, then
  Apply.
- Or in `config.env`: `RELAY_SOCKET=1` (the `--relay-socket` flag).

macrdp then also listens on

```
~/Library/Application Support/macrdp/relay.sock
```

in the home folder of the account macrdp runs as. The socket is mode 0600, and macrdp also
checks the user of each process that connects, so **the relay must run as the same user as
macrdp** (for example as a LaunchAgent of that user, not as root). The TCP port keeps working
as before.

## What the relay must send

Each connection must start with a PROXY protocol **version 2** header:

- the PROXY command (not LOCAL), for TCP over IPv4 or IPv6, with the client's address as the
  source;
- at most 512 bytes after the fixed 16-byte part (extensions after the addresses are allowed
  and ignored);
- within 5 seconds of connecting.

Then the client's RDP bytes, unchanged, in both directions. A connection without a valid
header is closed before macrdp sees it. Version 1 (text) headers are refused, which rules out
relays that only speak version 1, such as nginx's `stream` module.

## Example: HAProxy

[HAProxy](https://www.haproxy.org/) speaks version 2 to a Unix socket. A minimal
configuration that takes RDP on port 13389 and hands it to macrdp:

```
defaults
    mode tcp
    timeout connect 5s
    timeout client 1h
    timeout server 1h

frontend rdp
    bind :13389
    default_backend macrdp

backend macrdp
    server mac "unix@/Users/you/Library/Application Support/macrdp/relay.sock" send-proxy-v2
```

Replace `you` with the account name, keep the quotes (the path has a space), and run HAProxy
as that account. Point clients at port 13389. A tunnel in front of HAProxy (`ssh -L`,
cloudflared) that doesn't itself send a PROXY header makes every client look like
127.0.0.1 to HAProxy, and so to macrdp: they then all share one address for the login
guard (the rate limit, the cap on connections waiting to log in, and the lockout), and so
do direct connections from the Mac itself. With the relay socket on, macrdp doesn't exempt
127.0.0.1 from the guard (unless `GUARD_EXEMPT_LOOPBACK=1`), since a relay can name it for
a client that came from anywhere. HAProxy
limits a socket path to 93 characters, which leaves room for account names up to about 40
characters.

Tested with HAProxy 3.5 on macOS: the header carries the client's address and port, and the
RDP bytes follow unchanged.

## Limits on refused sign-ins

The lockout counts per address, and through the relay the address is whatever the relay says.
So refused sign-ins through the relay are also counted across all addresses: after 20 within
an hour, macrdp closes new relayed connections until the oldest refusal is an hour old.
Direct connections and sessions already open are not affected. Change the numbers with
`RELAY_MAX_FAILURES` and `RELAY_FAILURE_WINDOW_SECS` in `config.env` (`0` turns the cap off).

Two relayed connections that are open at the same time can't claim the same address and port;
the second is closed.

## Security

- Off by default. With it off, nothing listens on the socket.
- Only the account macrdp runs as can connect; other accounts on the Mac and anything on the
  network can't. The TCP port never reads a PROXY header, so nobody can claim an address there.
- A process running as your own account could connect and claim any address. That is the same
  boundary as macrdp's other local channels (such a process can already read the password
  macrdp keeps in the Keychain); see the helper-channels note in
  [macos-gotchas.md](macos-gotchas.md).
- Trust the relay: it decides which address the lockout counts. The cap above limits what a
  relay passing on wrong addresses can gain; sign-in itself still needs the password.
