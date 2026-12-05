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

The setup executable is written to `installer/dist/`. The wizard detects `g++`, `clang++`, `cl.exe`, `rustc`, and `cargo`, lets users choose an install directory, and offers PATH, `.fast` association, and configuration options. The native Inno uninstaller is registered with Windows Apps & Features.

## Linux

Build the root compiler first, then build the standalone GUI crate on Linux (or inside WSL):

```sh
cargo build --release
cargo build --release --manifest-path installer/gui/Cargo.toml --bin fastlang-setup-linux-x64
```

The Linux binary embeds the compiler and standard library and is produced at `installer/gui/target/release/fastlang-setup-linux-x64`. The wizard installs to `~/.local/share/fastlang` by default, optionally adds `~/.local/bin` to the user's shell PATH, and can initialize `~/.fast/config.toml`.

## Configuration safety

When selected, either installer creates the directory `~/.fast` and writes the default dependency entries only if `config.toml` does not already exist. Values are quoted as required by TOML and by FastLang's existing TOML parser; an existing user configuration is never replaced.

## Release builds

The workflow in `.github/workflows/release.yml` runs for `v*` tags, builds both GUI installers from the tagged source, and attaches the Windows x64 setup executable and Linux x64 binary to the GitHub Release. It fetches the ignored SQLite amalgamation source when it is absent from the checkout. Generated release files are kept in the ignored `installer/dist/` directory.