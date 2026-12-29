# A separate RDP password (design)

Status: design agreed, not built. Planned as opt-in for **1.1** (it changes the sign-in model and
touches both the server and the controller, so not a 1.0.x patch); possibly the default in 2.0.
Listed in `TODO.md` ("After 1.0", item 4).

## The problem

Today an RDP client signs in with the Mac account's own name and **login password**:

- The controller (or `dist/install.sh`) stores the login password in the Keychain, as the item
  with service `macrdp` and the account name (`security add-generic-password -s macrdp -a <user>`).
- At startup the server reads it (`read_password_from_keychain`, or `--password-file`,
  `--password`, the terminal prompt) and checks it once against the account with PAM
  (`auth::authenticate`, the `checkpw` service).
- It then hands that password to IronRDP (`server.set_credentials`). CredSSP/NLA checks each
  client's NTLM response against it. RDP sign-ins never reach PAM.
- Auto-unlock (`--auto-unlock`) types the same password into the lock screen.

So:

1. **A leaked RDP password is the Mac password.** Whoever has it can also log in at the Mac, unlock
   the Keychain, use `sudo` (for an admin account) and sign in to anything else that shares it.
2. **The most valuable secret on the Mac is stored for macrdp**, readable without a prompt by any
   process of the same user (see `docs/macos-gotchas.md`, the Keychain note). It is needed even
   when nothing but RDP uses it.
3. **Changing the Mac password breaks RDP** until the stored copy is updated: the next start fails
   the PAM check and waits (`auth_status`).
4. **The RDP password can't be rotated** without changing the Mac password, and it can't be made
   long and random without making the Mac password long and random too.

## The proposal

An opt-in **RDP password**: a separate secret, used only to sign in over RDP.

- **Where it lives:** its own Keychain item, service `macrdp-rdp`, account = the Mac account name,
  written and read through `/usr/bin/security` exactly like the current item (same trusted-app
  context, so the launchd-started server reads it without a prompt; see the Keychain note in
  `docs/macos-gotchas.md`, and don't move one side to the Security framework alone). A password
  file is the alternative, with the same rules as `--password-file` (owned by the user, mode 600
  or 400).
- **How clients sign in:** with the **Mac account name** and the RDP password. The name stays the
  account's, so the audit log, the lockout and everything keyed by user are unchanged, and a
  client's saved name keeps working; only its saved password changes.
- **What the server does:** passes the RDP password to `set_credentials` instead of the login
  password. **No PAM check** at startup: there is nothing to check it against. A missing or
  unreadable item makes the server wait as it does today (`auth_status`, reason "no password"),
  with its own message ("No RDP password in the Keychain").
- **No IronRDP change.** CredSSP needs the password (or its NT hash) on the server either way.

### Auto-unlock still needs the login password

Auto-unlock types the login password into the lock screen, so it must keep the login password:

| Separate RDP password | Auto-unlock | What is stored |
|---|---|---|
| off (today) | off or on | login password (`macrdp` item) |
| on | off | **RDP password only** (`macrdp-rdp` item); the login password isn't stored or read |
| on | on | both: RDP password for sign-in, login password (PAM-checked at startup, as now) for unlocking |

The middle row is the point: with auto-unlock off, the Mac's login password is no longer stored
anywhere for macrdp. The last row is allowed: forcing a choice would leave out the people most
likely to want this (headless Macs that lock on disconnect and unlock on reconnect), and it still
fixes problems 1, 3 (for sign-in) and 4, though not problem 2. The controller says so next to the
toggle ("auto-unlock still needs your Mac password stored").
Turning the separate password on doesn't delete the old item by itself; the controller offers to
remove it when auto-unlock is off.

### What it fixes and what it doesn't

- Fixed: a leaked RDP password no longer opens the Mac, the Keychain or `sudo`; it can be long
  and random (the controller generates one); it can be rotated alone; a Mac password change no
  longer stops RDP (unless auto-unlock is on).
- Not changed: guessing over RDP. The auth guard's per-address lockout and the relay limit apply
  as today. A generated password makes online guessing hopeless anyway.
- Not changed: a process running as the same user can still read the stored item without a
  prompt. It just gets a less valuable secret.
- **Not a reason to store an NT hash instead of the password.** For NTLM the hash is as good as
  the password (pass-the-hash), so it protects RDP no better; it would only hide the plaintext,
  which matters when the plaintext is reused elsewhere, and a separate password isn't. Not worth
  the change to IronRDP's credentials API.

## Configuration

- `config.env`: `RDP_PASSWORD=separate` (default `login`, today's behaviour), and optionally
  `RDP_PASSWORD_FILE=<path>` instead of the Keychain item. A key naming the source, rather than an
  on/off switch, leaves room for other sources later without a second key.
- Flags: `--rdp-password separate|login` and `--rdp-password-file <path>`. `--password`,
  `--password-file` and `--keychain` keep meaning the **login** password, so nothing existing
  changes meaning (`docs/compatibility.md`).

### The password itself

- **Generated by default, typed allowed.** The controller opens with a generated password and a
  Copy button; typing one's own is the second choice, since a generated one is awkward to enter
  on a phone.
- **Generated:** 24 characters from letters and digits without look-alikes (`0`/`O`, `1`/`l`/`I`),
  in groups of four joined by dashes (`k7Qm-x2Rt-…`), about 130 bits. Easy to read out or type.
- **Typed:** at least 12 characters, printable ASCII only. The server refuses a shorter one at
  startup with a clear message, so the option can't be weaker than a typical login password.
  Non-ASCII is refused because the server reads the Keychain with `find-generic-password -w`,
  which prints such a password as hex (`docs/macos-gotchas.md`). Fixing that read is a separate
  small fix worth doing anyway; the restriction can be lifted after it.
- `--skip-auth` is unchanged (dev only, loopback only).

## Controller

Connection › Account today has **Change Account Password…**. With the option:

- A toggle **Use a separate password for RDP**. Turning it on opens a sheet that **generates** a
  password (shown once, with Copy) or takes one typed twice, stores it, then reminds the user to
  update the password saved in their RDP clients.
- **Change RDP Password…** while it's on; **Change Account Password…** stays, shown only while
  auto-unlock is on (otherwise the login password isn't used).
- When it's on and auto-unlock is off: **Remove the stored Mac password** (deletes the `macrdp`
  item, after a confirmation).
- The password prompt on the first **Start** stays as it is (the login password); the separate
  password is turned on afterwards, from Settings.
- The status line's password problems name which password is missing.

## Compatibility and migration

- Off by default in 1.x: existing installs, clients and scripts are unchanged.
- Turning it on changes what clients must send, so it is the user's choice, made in the
  controller, never automatic.
- Making it the default (2.0 at the earliest) would break every saved client password on upgrade,
  so it would need a migration step: keep the login password working until the user sets an RDP
  password, then switch.

## Tests

- Rust: the password source chosen for each combination of the table above (pure function);
  `config.env` keys in `CONFIG_KEYS` and the loader; a `conn_test` that signs in with the RDP
  password and is refused with the login password (and the reverse with the option off).
- Controller: storing and reading the new item round-trips, through the same `security -i` path
  as `KeychainPasswordTests`; the toggle's states.
- Live: mstsc, Windows App and FreeRDP sign in with the RDP password; a Mac password change
  doesn't stop RDP; auto-unlock still unlocks with both stored; the old item is really gone after
  **Remove**.

## Decisions (2026-12-29)

1. Names: `RDP_PASSWORD=separate|login` and `--rdp-password`, not an on/off switch.
2. Passwords: generated by default, typed allowed (at least 12 characters).
3. A separate password together with auto-unlock is allowed, with the controller saying the login
   password stays stored.
4. Printable ASCII only; generated ones are 24 characters in dash-separated groups of four.
5. Release: 1.1, after a live test on mstsc, Windows App and FreeRDP.
