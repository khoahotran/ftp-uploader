# ftp-uploader

A small Rust CLI that uploads files to a plain-FTP server, configured through
environment variables (or a `.env` file), optionally through a SOCKS5 or HTTP
`CONNECT` proxy. Single static binary
(~0.5 MB), no runtime needed.

This is the Rust rewrite of an earlier Bun/TypeScript tool (since removed). Same
command line, but settings now come from the environment instead of a JSON file.

## Install

```bash
cargo install --path .        # installs `ftp-upload` into ~/.cargo/bin
# or just build it:
cargo build --release         # target/release/ftp-upload (.exe on Windows)
```

### Toolchain notes

- **Windows (recommended):** rustup's default `msvc` toolchain plus Visual Studio
  Build Tools with the C++ workload. Installing the Build Tools needs admin rights
  (a UAC prompt) and about 5.5 GB:

  ```powershell
  winget install Microsoft.VisualStudio.BuildTools --override "--passive --wait --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
  rustup default stable-x86_64-pc-windows-msvc
  ```

  `Microsoft.VisualStudio.BuildTools` is the 2026 edition (tested: 18.13.2 with
  rustc 1.100.1); use `Microsoft.VisualStudio.2022.BuildTools` for 2022. Build
  Tools carry Visual Studio licence terms: check them before installing on a
  company machine.
- **Windows without admin rights:** `rustup default stable-x86_64-pc-windows-gnu`
  builds this crate, because the `gnu` toolchain ships its own linker and the crate
  is pure Rust. Crates that need a C compiler or `dlltool` will not build with it.
- **Linux / WSL:** the default toolchain and `gcc` are enough.

## Configure

Settings are `FTPU_*` environment variables. An env file supplies any that are not
set in the real environment: `.env` in the working directory (optional), or the file
you name with `--env-file` (which must exist, and replaces `.env`, they are not
merged). Highest priority first: command-line flags, real environment variables,
the env file.

| Setting    | Variable          | Default  | Notes                                               |
|------------|-------------------|----------|-----------------------------------------------------|
| host       | `FTPU_HOST`       | required | FTP server hostname/IP                              |
| user       | `FTPU_USER`       | required | FTP username                                        |
| password   | `FTPU_PASSWORD`   | required | FTP password                                        |
| port       | `FTPU_PORT`       | 21       | Integer 1-65535                                     |
| secure     | `FTPU_SECURE`     | false    | Must be false: FTPS is not supported                |
| remote dir | `FTPU_REMOTE_DIR` | `/`      | Created if missing                                  |
| base URL   | `FTPU_BASE_URL`   |          | Public address of the remote dir; enables `URL:` lines |
| proxy      | `FTPU_PROXY`      |          | Proxy URL, or `off`; see [Proxy](#proxy)             |

The usual way:

```bash
cp .env.example .env          # then edit .env; it is git-ignored
```

To run from any directory, keep the file in one place and point to it:

```powershell
ftp-upload .\shot.png --env-file C:\Users\me\.ftp-upload.env
```

or set variables yourself:

```powershell
$env:FTPU_HOST = "ftp.example.com"; $env:FTPU_USER = "me"; $env:FTPU_PASSWORD = "..."
```

`.env` and `*.log` are git-ignored. Only `FTPU_*` names are read; an unrelated
`FTP_PROXY` is ignored. Boolean values accept `true/false`, `1/0`, `yes/no`, `on/off`.

A bad value (`FTPU_PORT=abc`, `FTPU_SECURE=maybe`) is an error, not a silent default. Error messages name the variable but never print its value.

## Usage

```bash
ftp-upload <file...> [--env-file <path>] [--remote-dir <dir>] [--proxy <url>]
```

`<file...>` is one or more literal paths and/or glob patterns (`*`, `?`, `[ ]`),
expanded by the tool itself, so quoted globs work in PowerShell too.

```bash
ftp-upload ./photo.png
ftp-upload ./a.png ./b.png
ftp-upload './images/*.png'
ftp-upload ./logo.png './shots/*.jpg' --remote-dir /images/2026
```

```
Uploaded -> /images/photo.png
URL: https://cdn.example.com/images/photo.png
```

For several files each one is reported, followed by a summary. The exit code is
non-zero if any file failed.

```
Uploaded -> /images/a.png
Failed  -> ./missing.png: File not found: ./missing.png
1 uploaded, 1 failed
```

Behaviour worth knowing:

- Files are stored by **base name**. Two arguments with the same base name are
  not allowed in one run: the second one fails instead of overwriting the first.
- `--remote-dir` inside the configured `remoteDir` extends the printed URL
  (`/images` + `--remote-dir /images/2026` gives `.../images/2026/a.png`). Outside
  it, the upload still happens but no URL is printed, because it would be a guess.
- Globs match files only, `*` skips dot-files, matches of one pattern are sorted.

## Proxy

```
FTPU_PROXY=http://puser:ppass@proxy.corp:8080
FTPU_PROXY=socks5://proxy.corp:1080
FTPU_PROXY=off
```

- The scheme is `socks5` (also `socks5h`) or `http`; `user:pass@` is optional
  (SOCKS5 username/password, or HTTP Basic proxy auth) and may be percent-encoded.
  `off` (or `false`, `0`, `no`) disables it.
- The control connection **and** every passive data connection go through the proxy.
- HTTP proxies are used via `CONNECT` to the FTP port and to the random high
  ports of passive transfers. Many corporate proxies allow `CONNECT` to port 443
  only and will refuse these; the proxy's refusal is printed as-is.
- `--proxy socks5://user:pass@host:1080` (or `http://...`) overrides `FTPU_PROXY`.
  Credentials in `--proxy` show up in shell history and the process list, so
  prefer `FTPU_PROXY` for secrets.

## Security

Plain FTP sends credentials and file contents **unencrypted**: fine on a trusted
LAN, avoid it over the public internet. A password in `.env` is
plaintext on disk (the file is git-ignored); a real environment variable keeps it
off disk but is visible to other processes of the same user.

## Differences from the earlier Bun version

- No FTPS (`secure: true` is rejected with a clear message).
- Settings come from `FTPU_*` environment variables or a `.env` file; the JSON
  config file and `--config` are gone.
- A bad setting value is an error instead of a silent default.
- The `URL:` line follows `--remote-dir` (it used to ignore it).
- Duplicate base names in one run fail instead of overwriting each other.
- Glob matches are sorted and `*` skips dot-files.
- `-h` works as well as `--help`.

## Development

```bash
cargo test         # 125 tests: unit, CLI binary, and end-to-end against fake FTP/proxy servers
```

- `src/proxy.rs` SOCKS5 / HTTP CONNECT handshakes and `--proxy` URL parsing
- `src/ftp.rs` the FTP client (login, `CWD`/`MKD`, passive `STOR`)
- `src/uploader.rs` batch logic behind an `FtpClient` trait (mocked in tests)
- `src/env.rs` `FTPU_*` variables and the env-file reader
- `src/config.rs` turns the environment into validated settings
- `src/expand.rs`, `src/url.rs`, `src/cli.rs`
- `tests/e2e.rs` the real client against fake servers (the proxies rewrite
  `ftp.test` to 127.0.0.1, so a test can only pass by really using the proxy)
- `tests/cli.rs` runs the compiled `ftp-upload` binary

Git: `main` is the stable branch; changes go in small commits using
conventional prefixes (`feat`, `fix`, `test`, `docs`, `chore`), each with the
tests passing.
