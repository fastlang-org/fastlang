use eframe::egui;
use include_dir::{include_dir, Dir, DirEntry};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

const LOGO_PNG: &[u8] = include_bytes!("../../assets/fastlang.png");
const FASTLANG_BINARY: &[u8] = include_bytes!("../../../target/release/fast_lang");
static STDLIB: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/../../src/std");

#[derive(Clone, Debug)]
enum InstallEvent {
    Progress(f32, String),
    Finished(Result<(), String>),
}

struct SetupApp {
    stage: usize,
    install_path: String,
    add_to_path: bool,
    initialize_config: bool,
    detected: Vec<(&'static str, bool)>,
    compiler: String,
    logo: egui::TextureHandle,
    progress: f32,
    progress_message: String,
    error: Option<String>,
    receiver: Option<Receiver<InstallEvent>>,
}

impl SetupApp {
    fn new(context: &eframe::CreationContext<'_>) -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let available = |name: &str| {
            Command::new(name)
                .arg("--version")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|status| status.success())
                .unwrap_or(false)
        };
        let detected = vec![
            ("g++", available("g++")),
            ("clang++", available("clang++")),
            ("rustc", available("rustc")),
            ("cargo", available("cargo")),
        ];
        let compiler = if detected
            .iter()
            .any(|(name, found)| *name == "g++" && *found)
        {
            "g++"
        } else if detected
            .iter()
            .any(|(name, found)| *name == "clang++" && *found)
        {
            "clang++"
        } else {
            "g++"
        }
        .to_string();

        let image = image::load_from_memory(LOGO_PNG).expect("embedded logo PNG must be valid");
        let rgba = image.to_rgba8();
        let texture = context.egui_ctx.load_texture(
            "fastlang-logo",
            egui::ColorImage::from_rgba_unmultiplied(
                [image.width() as usize, image.height() as usize],
                rgba.as_raw(),
            ),
            egui::TextureOptions::LINEAR,
        );

        Self {
            stage: 0,
            install_path: home
                .join(".local")
                .join("share")
                .join("fastlang")
                .to_string_lossy()
                .into_owned(),
            add_to_path: true,
            initialize_config: true,
            detected,
            compiler,
            logo: texture,
            progress: 0.0,
            progress_message: "Ready to install".to_string(),
            error: None,
            receiver: None,
        }
    }

    fn start_install(&mut self) {
        let root = PathBuf::from(self.install_path.trim());
        let add_to_path = self.add_to_path;
        let initialize_config = self.initialize_config;
        let compiler = self.compiler.clone();
        let (sender, receiver) = mpsc::channel();
        self.receiver = Some(receiver);
        self.progress = 0.0;
        self.progress_message = "Preparing installation".to_string();
        self.error = None;
        self.stage = 3;

        std::thread::spawn(move || {
            let result = install(&root, add_to_path, initialize_config, &compiler, &sender);
            let _ = sender.send(InstallEvent::Finished(result));
        });
    }

    fn poll_install(&mut self) {
        let events: Vec<_> = self
            .receiver
            .as_ref()
            .map(|receiver| receiver.try_iter().collect())
            .unwrap_or_default();
        for event in events {
            match event {
                InstallEvent::Progress(progress, message) => {
                    self.progress = progress;
                    self.progress_message = message;
                }
                InstallEvent::Finished(Ok(())) => {
                    self.progress = 1.0;
                    self.progress_message = "Installation complete".to_string();
                    self.stage = 4;
                    self.receiver = None;
                    break;
                }
                InstallEvent::Finished(Err(error)) => {
                    self.error = Some(error);
                    self.receiver = None;
                    break;
                }
            }
        }
    }

    fn draw_header(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.image((self.logo.id(), egui::vec2(78.0, 78.0)));
            ui.vertical(|ui| {
                ui.heading("FastLang Setup");
                ui.label("Native compiler installation wizard");
            });
        });
        ui.separator();
    }

    fn draw_toolchain(&self, ui: &mut egui::Ui) {
        ui.heading("Toolchain status");
        ui.add_space(8.0);
        for (name, found) in &self.detected {
            let status = if *found { "Detected" } else { "Not found" };
            ui.label(format!("{name}: {status}"));
        }
        if !self
            .detected
            .iter()
            .any(|(name, found)| (*name == "g++" || *name == "clang++") && *found)
        {
            ui.add_space(10.0);
            ui.colored_label(
                egui::Color32::from_rgb(170, 55, 20),
                "Warning: no C++ compiler was detected; native builds may not work.",
            );
        }
    }

    fn draw_options(&mut self, ui: &mut egui::Ui) {
        ui.heading("Install location and options");
        ui.add_space(8.0);
        ui.label("Installation folder");
        ui.text_edit_singleline(&mut self.install_path);
        ui.add_space(10.0);
        ui.checkbox(&mut self.add_to_path, "Add ~/.local/bin to PATH");
        ui.checkbox(
            &mut self.initialize_config,
            "Initialize ~/.fast/config.toml (never overwrite an existing file)",
        );
        ui.add_space(8.0);
        ui.label(format!(
            "Detected C++ compiler for config: {}",
            self.compiler
        ));
    }

    fn draw_progress(&self, ui: &mut egui::Ui) {
        ui.heading("Installing FastLang");
        ui.add_space(16.0);
        ui.add(egui::ProgressBar::new(self.progress).show_percentage());
        ui.label(&self.progress_message);
        if let Some(error) = &self.error {
            ui.add_space(10.0);
            ui.colored_label(egui::Color32::RED, error);
        }
    }
}

impl eframe::App for SetupApp {
    fn update(&mut self, context: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_install();
        context.request_repaint_after(Duration::from_millis(100));

        egui::CentralPanel::default().show(context, |ui| {
            self.draw_header(ui);
            ui.add_space(16.0);
            match self.stage {
                0 => {
                    ui.heading("Welcome to FastLang");
                    ui.add_space(8.0);
                    ui.label("This wizard installs the FastLang compiler and standard library.");
                    ui.add_space(18.0);
                    ui.label("This is a preliminary installer prototype prepared with AI assistance. The FastLang logo is original artwork by the project author. FastLang does not endorse or encourage AI-generated content.");
                }
                1 => self.draw_toolchain(ui),
                2 => self.draw_options(ui),
                3 => self.draw_progress(ui),
                _ => {
                    ui.heading("FastLang is ready");
                    ui.add_space(10.0);
                    ui.label(format!("Installed to {}", self.install_path));
                    ui.label("Open a new terminal to use the fast command.");
                }
            }

            ui.with_layout(egui::Layout::bottom_up(egui::Align::RIGHT), |ui| {
                ui.horizontal(|ui| {
                    if self.stage > 0 && self.stage < 3 && ui.button("Back").clicked() {
                        self.stage -= 1;
                    }
                    if self.stage == 0 || self.stage == 1 {
                        if ui.button("Next").clicked() {
                            self.stage += 1;
                        }
                    } else if self.stage == 2 {
                        let disabled = self.install_path.trim().is_empty();
                        if ui.add_enabled(!disabled, egui::Button::new("Install")).clicked() {
                            self.start_install();
                        }
                    } else if self.stage == 3 && self.error.is_some() {
                        if ui.button("Back to options").clicked() {
                            self.stage = 2;
                        }
                    } else if self.stage == 4 && ui.button("Finish").clicked() {
                        context.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
            });
        });
    }
}

fn install(
    root: &Path,
    add_to_path: bool,
    initialize_config: bool,
    compiler: &str,
    sender: &Sender<InstallEvent>,
) -> Result<(), String> {
    fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let root = fs::canonicalize(root).map_err(|error| error.to_string())?;
    fs::create_dir_all(root.join("bin")).map_err(|error| error.to_string())?;
    fs::create_dir_all(root.join("lib")).map_err(|error| error.to_string())?;
    let binary_path = root.join("bin").join("fast");
    fs::write(&binary_path, FASTLANG_BINARY).map_err(|error| error.to_string())?;
    set_progress(sender, 0.15, "Installing the compiler");

    let total = count_files(&STDLIB) + STDLIB.get_dir("clib").map(count_files).unwrap_or(0);
    let mut copied = 0usize;
    copy_directory(
        &STDLIB,
        STDLIB.path(),
        &root.join("std"),
        &mut copied,
        total,
        sender,
    )?;
    if let Some(clib) = STDLIB.get_dir("clib") {
        copy_directory(
            clib,
            clib.path(),
            &root.join("clib"),
            &mut copied,
            total,
            sender,
        )?;
    }

    if initialize_config {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| "Could not determine the current user's home directory".to_string())?;
        ensure_config(&home.join(".fast").join("config.toml"), compiler)
            .map_err(|error| error.to_string())?;
    }
    set_progress(sender, 0.92, "Saving selected options");

    if add_to_path {
        add_path_entry(&binary_path).map_err(|error| error.to_string())?;
    }
    set_progress(sender, 1.0, "Installation complete");
    Ok(())
}

fn count_files(directory: &Dir<'_>) -> usize {
    directory
        .entries()
        .iter()
        .map(|entry| match entry {
            DirEntry::Dir(child) => count_files(child),
            DirEntry::File(file) => usize::from(!is_object_file(file.path())),
        })
        .sum()
}

fn copy_directory(
    directory: &Dir<'_>,
    source_root: &Path,
    destination_root: &Path,
    copied: &mut usize,
    total: usize,
    sender: &Sender<InstallEvent>,
) -> Result<(), String> {
    for entry in directory.entries() {
        match entry {
            DirEntry::Dir(child) => {
                copy_directory(child, source_root, destination_root, copied, total, sender)?;
            }
            DirEntry::File(file) => {
                if is_object_file(file.path()) {
                    continue;
                }
                let relative = file
                    .path()
                    .strip_prefix(source_root)
                    .map_err(|error| error.to_string())?;
                let destination = destination_root.join(relative);
                if let Some(parent) = destination.parent() {
                    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
                }
                fs::write(destination, file.contents()).map_err(|error| error.to_string())?;
                *copied += 1;
                let fraction = 0.15 + 0.7 * (*copied as f32 / total.max(1) as f32);
                set_progress(sender, fraction.min(0.88), "Copying standard library files");
            }
        }
    }
    Ok(())
}

fn is_object_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|extension| extension.to_str()),
        Some("o" | "obj")
    )
}

fn set_progress(sender: &Sender<InstallEvent>, fraction: f32, message: &str) {
    let _ = sender.send(InstallEvent::Progress(fraction, message.to_string()));
}

fn ensure_config(path: &Path, compiler: &str) -> std::io::Result<bool> {
    let parent = path.parent().expect("config file has a parent directory");
    fs::create_dir_all(parent)?;
    let contents = config_contents(compiler);
    let mut file = match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(error) => return Err(error),
    };
    file.write_all(contents.as_bytes())?;
    Ok(true)
}

fn config_contents(compiler: &str) -> String {
    format!(
        "library_paths = []\ndefault_backend = \"cpp\"\ncxx_compiler = \"{compiler}\"\n\
         \n[dependencies.sqlite3]\nname = \"sqlite3\"\nversion = \"3.36.0\"\nurl = \"https://www.sqlite.org/2021/sqlite-amalgamation-3360000.zip\"\ndescription = \"SQLite Embedded Database Engine C Amalgamation\"\n\
         \n[dependencies.curl]\nname = \"curl\"\nversion = \"7.80.0\"\nurl = \"https://github.com/curl/curl/archive/refs/tags/curl-7_80_0.zip\"\ndescription = \"Command line tool and library for transferring data with URLs\"\n\
         \n[dependencies.zlib]\nname = \"zlib\"\nversion = \"1.2.11\"\nurl = \"https://github.com/madler/zlib/archive/refs/tags/v1.2.11.zip\"\ndescription = \"Zlib Compression Library\"\n\
         \n[dependencies.openssl]\nname = \"openssl\"\nversion = \"3.0.0\"\nurl = \"https://github.com/openssl/openssl/archive/refs/tags/openssl-3.0.0.zip\"\ndescription = \"OpenSSL Cryptography and SSL/TLS Toolkit\"\n"
    )
}

fn add_path_entry(binary: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::symlink;

    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "HOME is not set"))?;
    let local_bin = home.join(".local").join("bin");
    fs::create_dir_all(&local_bin)?;
    let link = local_bin.join("fast");
    if link.symlink_metadata().is_ok() {
        if fs::read_link(&link).ok().as_deref() == Some(binary) {
            return Ok(());
        }
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("{} already exists; it was not replaced", link.display()),
        ));
    }
    symlink(binary, link)?;

    let profile = home.join(".profile");
    let profile_contents = fs::read_to_string(&profile).unwrap_or_default();
    let path_line = "export PATH=\"$HOME/.local/bin:$PATH\"";
    if !profile_contents.contains(path_line) {
        let mut file = OpenOptions::new().create(true).append(true).open(profile)?;
        if !profile_contents.is_empty() && !profile_contents.ends_with('\n') {
            writeln!(file)?;
        }
        writeln!(file, "{path_line}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{config_contents, ensure_config};
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn generated_config_is_valid_toml_and_contains_dependencies() {
        let parsed: toml::Value = toml::from_str(&config_contents("clang++")).unwrap();
        assert_eq!(parsed["default_backend"].as_str(), Some("cpp"));
        assert_eq!(parsed["cxx_compiler"].as_str(), Some("clang++"));
        assert_eq!(
            parsed["dependencies"]["sqlite3"]["version"].as_str(),
            Some("3.36.0")
        );
        assert_eq!(
            parsed["dependencies"]["curl"]["url"].as_str(),
            Some("https://github.com/curl/curl/archive/refs/tags/curl-7_80_0.zip")
        );
    }

    #[test]
    fn config_creation_never_replaces_existing_file() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("fastlang-installer-test-{unique}"));
        let fresh_config = directory.join("fresh").join(".fast").join("config.toml");
        assert!(ensure_config(&fresh_config, "g++").unwrap());
        let generated: toml::Value =
            toml::from_str(&fs::read_to_string(&fresh_config).unwrap()).unwrap();
        assert_eq!(generated["cxx_compiler"].as_str(), Some("g++"));

        let config = directory.join(".fast").join("config.toml");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(&config, "user-owned config\n").unwrap();

        assert!(!ensure_config(&config, "g++").unwrap());
        assert_eq!(fs::read_to_string(&config).unwrap(), "user-owned config\n");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn embedded_standard_library_copies_without_object_files() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("fastlang-stdlib-test-{unique}"));
        let (sender, _receiver) = std::sync::mpsc::channel::<super::InstallEvent>();
        let mut copied = 0;
        super::copy_directory(
            &super::STDLIB,
            super::STDLIB.path(),
            &directory,
            &mut copied,
            super::count_files(&super::STDLIB),
            &sender,
        )
        .unwrap();

        assert!(directory.join("collections.fast").is_file());
        assert!(directory.join("clib/sqlite3.c").is_file());
        assert!(!directory.join("clib/sqlite3.o").exists());
        assert!(copied > 0);
        fs::remove_dir_all(directory).unwrap();
    }
}

fn main() -> eframe::Result<()> {
    let rgba = image::load_from_memory(LOGO_PNG)
        .expect("embedded logo PNG must be valid")
        .to_rgba8();
    let icon = egui::IconData {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([720.0, 560.0])
            .with_min_inner_size([600.0, 460.0])
            .with_icon(std::sync::Arc::new(icon)),
        ..Default::default()
    };
    eframe::run_native(
        "FastLang Setup",
        options,
        Box::new(|context| Ok(Box::new(SetupApp::new(context)))),
    )
}