# Contributing

Lanes is a personal project, maintained in spare time and written entirely by AI. Its author
doesn't review code line by line and doesn't know Rust, so pull requests are tested, not reviewed
in depth. Bug reports, ideas and pull requests are
welcome. Answers may take a while.

## Reporting a bug

Open an issue with the bug template. What helps most:

- Both machines: Windows or macOS version, and the Lanes build (shown at the bottom right of the
  window, or `lanes --version`)
- What you did, what you expected, what happened
- The logs of both machines: `%APPDATA%\Lanes\logs\` on Windows,
  `~/Library/Application Support/Lanes/logs/` on a Mac (**Settings → Open log** opens it)
- The result of **Settings → Check this PC** (or **Check this Mac**)

Logs hold machine names, addresses and app names. Look through them before you post.

Security problems go privately, not into an issue: see [SECURITY.md](SECURITY.md).

## Changing code

1. Read [docs/BUILD.md](docs/BUILD.md) and [docs/DESIGN.md](docs/DESIGN.md).
2. Before a pull request:

   ```
   cargo fmt --all
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   ```

3. Commits follow [Conventional Commits](https://www.conventionalcommits.org) (`fix(mac): …`,
   `feat: …`), one feature per commit. No version numbers: release-please works them out from the commits.
4. Bigger changes: open an issue first, so we can agree on the approach.

Contributions are licensed as MIT or Apache-2.0, like the rest of Lanes.
