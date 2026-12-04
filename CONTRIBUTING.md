# Contributing to macrdp

Thanks for helping. Bug reports, client-compatibility reports and pull requests are all welcome.
macrdp is maintained by one person, so the notes below are mostly about making a change easy to
review and safe to merge.

## Before you start

- **Search the open issues and pull requests first.** Someone may already be on it.
- **For anything larger than a fix, open an issue first** and describe the approach. It saves
  you from building something that won't fit.
- **Security problems go through private reporting, not issues:** see [SECURITY.md](SECURITY.md).

## Building and running

You need a Mac with Apple Silicon and a stable Rust toolchain. [docs/cli.md](docs/cli.md) has the
build and run commands, every flag, and how to connect a client. Two macOS permissions are
needed to run the server: Screen Recording and Accessibility.

## Checks to run

Pull-request CI runs the format check and the tests on Linux and macOS, and the release build adds
clippy, so run all three before pushing:

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

If you change dependencies, also run `cargo deny check advisories bans sources`.

## Testing with a real client

A clean log isn't proof that a change works. Connect a real client and exercise what you
changed, then say in the pull request what you used:

- the client and its version: mstsc (which Windows version), Windows App (macOS, Windows, iOS
  or Android), FreeRDP;
- what you did and what you saw.

Clients differ more than you'd expect: FreeRDP tolerates protocol mistakes that mstsc rejects,
and Windows 10 mstsc behaves differently from Windows 11's. If you could only test one client,
say which ones you didn't test.

## Writing the change

- Follow [docs/conventions.md](docs/conventions.md): macOS-only code behind
  `#[cfg(target_os = "macos")]` with a stub (the protocol layer builds on Linux CI), a new feature
  as its own module behind a flag, and errors that name the permission or service that's missing.
- Read the matching doc before working in an area: [docs/architecture.md](docs/architecture.md),
  [docs/known-quirks.md](docs/known-quirks.md) and [docs/macos-gotchas.md](docs/macos-gotchas.md)
  hold the hard-won details, including things that were tried and don't work.
- Add a unit test for logic you add or fix; a test that fails without your fix is the best kind.
- Update the docs when behaviour changes. If the controller's settings window changes, regenerate
  the user manual's screenshots (`gui/.build/release/macrdptray --render-screenshots
  docs/images/manual`) and update [docs/user-manual.md](docs/user-manual.md).
- Changes to the `ironrdp-*` crates go to the IronRDP fork, not into macrdp; see
  [docs/ironrdp-divergences.md](docs/ironrdp-divergences.md). Where possible, the better home is
  [upstream IronRDP](https://github.com/Devolutions/IronRDP).

## The pull request

- Use [Conventional Commits](https://www.conventionalcommits.org/) for titles: `fix: …`,
  `feat: …`, `docs: …`, `test: …`.
- Keep a pull request to one change.
- A description that works well here:
  - **Issue:** what's wrong, for whom (client, version, setting);
  - **Steps:** how to reproduce it;
  - **Expected / Actual;**
  - **Fix:** what changed and why;
  - **Testing:** the checks above, the clients you tested, and what you didn't test.
- CI on a pull request from an outside contributor waits for the maintainer's approval, so don't
  worry if checks don't start right away.

## License

macrdp is dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE). By
contributing, you agree that your contributions are licensed the same way.
