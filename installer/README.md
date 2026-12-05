# FastLang GUI installers

This directory contains the Windows Inno Setup wizard, the standalone Linux `eframe`/`egui` installer, release automation, and the original logo assets. Both installers bundle the compiler built from the current source, the standard library from `src/std`, and its C library files. The compiler creates project-specific `build/lib` and `build/clib` directories when building a project; there is no checked-in top-level `lib` source directory.

> **Transparency notice:** This is a preliminary installer prototype prepared with AI assistance. The FastLang logo artwork was created by the project author; no AI-generated artwork is included. FastLang does not endorse or encourage AI-generated content.

## Branding assets

`assets/fast.png` and `assets/fast_white.png` are the supplied logo variants. Regenerate the installer assets with Python and Pillow:

```powershell
python installer\scripts\generate_assets.py
```

This generates `assets/fastlang.ico`, `assets/fastlang.png` (256×256), `assets/wizard_small.bmp` (55×55), and `assets/wizard_banner.bmp` (164×314).

## Windows

Install Rust and Inno Setup 6, then run these commands from the repository root:

```powershell
cargo build --release
& 'C:\Program Files (x86)\Inno Setup 6\ISCC.exe' 'installer\windows\fastlang.iss'
```

The setup executable is written to `installer/dist/FastLang-Setup-<version>-win64.exe`. The wizard detects `g++`, `clang++`, `cl.exe`, `rustc`, and `cargo`, lets users choose a compiler executable and CLI command name, and offers PATH, `.fast` association, and configuration options. An optional `winget` task attempts to install missing tools; unavailable tools do not block FastLang installation. The native Inno uninstaller is registered with Windows Apps & Features.

## Linux

### Headless CLI packages

The CLI and its `.deb`/`.rpm` packages have no GUI build or runtime dependencies:

```sh
cargo build --release
bash installer/scripts/package_linux.sh 0.1.6-a8nf
```

The packages install `fast` and `std/` into system paths; install the Debian package with `sudo apt install ./installer/dist/FastLang-Setup-<version>-linux-x64.deb`. The compiler discovers the bundled standard library at `/usr/share/fastlang/std`.

### Optional GUI portable bundle

Only this standalone `egui` installer needs GUI development libraries. Check, test, and build it separately on Linux:

```sh
cargo check --manifest-path installer/gui/Cargo.toml --bin fastlang-setup-linux-x64
cargo test --manifest-path installer/gui/Cargo.toml
cargo build --release --manifest-path installer/gui/Cargo.toml --bin fastlang-setup-linux-x64
```

The Linux binary embeds the compiler and standard library and is produced at `installer/gui/target/release/fastlang-setup-linux-x64`. The wizard installs to `~/.local/share/fastlang` by default, optionally adds `~/.local/bin` to the user's shell PATH, and can initialize `~/.fast/config.toml`. It supports `g++`, `clang++`, `cl.exe`, or a custom compiler command/path, which can be entered or browsed to; optional dependency installation uses `apt-get`, `dnf`, or `pacman` and never blocks the installer when unavailable.

Install the `rpm` package builder and create the portable archive:

```sh
bash installer/scripts/package_portable_linux.sh 0.1.6-a8nf
```

The portable archive contains `fast`, the GUI installer, `std/`, `clib/`, and `lib/`.

## Configuration safety

When selected, either installer creates the directory `~/.fast` and writes the default dependency entries only if `config.toml` does not already exist. Values are quoted as required by TOML and by FastLang's existing TOML parser; an existing user configuration is never replaced.

## Release builds

The workflow in `.github/workflows/release.yml` runs for `v*` tags, builds the Windows setup and Linux `.deb`, `.rpm`, and portable archive from the tagged source, and attaches all artifacts plus `SHA256SUMS.txt` to the GitHub Release. It fetches the ignored SQLite amalgamation source when it is absent from the checkout. Windows signing is skipped unless both `WINDOWS_CERT_BASE64` and `WINDOWS_CERT_PASSWORD` secrets are configured. Release notes include the usual SmartScreen guidance. Generated release files are kept in the ignored `installer/dist/` directory.