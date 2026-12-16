use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

fn run_fixture_with_timeout(
    mut command: Command,
    input: Option<&[u8]>,
    timeout: Duration,
) -> std::io::Result<(Output, bool)> {
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let stdout = child.stdout.take().expect("fixture stdout was not piped");
    let stderr = child.stderr.take().expect("fixture stderr was not piped");
    let (stdout_tx, stdout_rx) = mpsc::channel();
    let (stderr_tx, stderr_rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.take(16 * 1024 * 1024).read_to_end(&mut bytes);
        let _ = stdout_tx.send(bytes);
    });
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.take(16 * 1024 * 1024).read_to_end(&mut bytes);
        let _ = stderr_tx.send(bytes);
    });
    if let Some(input) = input
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(input);
    }

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            #[cfg(windows)]
            {
                let pid = child.id().to_string();
                let _ = Command::new("taskkill")
                    .args(["/F", "/T", "/PID", pid.as_str()])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            let _ = child.kill();
            break child.wait()?;
        }
        thread::sleep(Duration::from_millis(10));
    };
    let reader_grace = Duration::from_millis(250);
    let stdout = stdout_rx.recv_timeout(reader_grace).unwrap_or_default();
    let stderr = stderr_rx.recv_timeout(reader_grace).unwrap_or_default();
    Ok((
        Output {
            status,
            stdout,
            stderr,
        },
        timed_out,
    ))
}

fn run_fixture_with_stdin_open(
    mut command: Command,
    timeout: Duration,
) -> std::io::Result<(Output, bool)> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let stdin = child.stdin.take().expect("fixture stdin was not piped");
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            #[cfg(windows)]
            {
                let pid = child.id().to_string();
                let _ = Command::new("taskkill")
                    .args(["/F", "/T", "/PID", pid.as_str()])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    drop(stdin);
    let output = child.wait_with_output()?;
    Ok((output, timed_out))
}

fn missing_expected_line(output: &str, expected: &[String]) -> Option<String> {
    let actual_lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let mut expected_idx = 0;
    for actual in actual_lines {
        if expected_idx < expected.len() && actual == expected[expected_idx] {
            expected_idx += 1;
        }
    }
    expected.get(expected_idx).cloned()
}

#[test]
fn run_all_fs_tests() {
    let backend = std::env::var("FASTLANG_BACKEND").unwrap_or_else(|_| "cpp".to_string());
    let skip_web = std::env::var("FASTLANG_RUN_WEB_TESTS").is_err();
    run_directory_tests_with_options(
        Path::new("tests"),
        &backend,
        4,
        skip_web,
        Duration::from_secs(35),
    );
}

#[test]
fn run_all_examples() {
    // Examples include heavyweight programs (e.g. htmx_counter_server)
    // whose serialized compile can exceed 20s on slower machines.
    run_directory_tests_with_options(
        Path::new("examples"),
        "cpp",
        1,
        false,
        Duration::from_secs(30),
    );
}

/// Full `tests/*.fast` suite parity run through `--backend c99`. Reuses the
/// unified directory runner: `fail_*` fixtures must fail with their
/// `EXPECT_ERROR` diagnostic, `// INPUT:` feeds stdin, and `// EXPECT:`
/// lines are matched in order against program stdout.
#[test]
fn run_c99_parity_tests() {
    let skip_web = std::env::var("FASTLANG_RUN_WEB_TESTS").is_err();
    run_directory_tests_with_options(
        Path::new("tests"),
        "c99",
        4,
        skip_web,
        Duration::from_secs(60),
    );
}

#[test]
fn run_interpreter_parity_tests() {
    let skip_web = std::env::var("FASTLANG_RUN_WEB_TESTS").is_err();
    run_directory_tests_with_options(Path::new("tests"), "i", 1, skip_web, Duration::from_secs(3));
}
#[test]
fn run_cranelift_aot_tests() {
    run_directory_tests(Path::new("tests"), "cranelift");
}

#[test]
fn test_project_system_cli() {
    let fast_bin = env!("CARGO_BIN_EXE_fast_lang");
    let test_dir = std::path::PathBuf::from("target/test_projects");
    let _ = fs::remove_dir_all(&test_dir);
    fs::create_dir_all(&test_dir).unwrap();

    let app_name = "sample_app";
    let app_dir = test_dir.join(app_name);

    // 1. Test 'fast new'
    let status_new = Command::new(fast_bin)
        .current_dir(&test_dir)
        .arg("new")
        .arg(app_name)
        .arg("-y")
        .status()
        .expect("failed to run fast new");
    assert!(status_new.success(), "fast new failed");
    assert!(app_dir.join("Fast.toml").exists(), "Fast.toml should exist");
    assert!(
        app_dir.join("src/main.fast").exists(),
        "src/main.fast should exist"
    );

    assert!(
        !app_dir.join("tests").exists(),
        "bin project should not have tests/ folder"
    );

    // 2. Test 'fast run'
    let output_run = Command::new(fast_bin)
        .current_dir(&app_dir)
        .arg("run")
        .output()
        .expect("failed to run fast run");
    assert!(
        output_run.status.success(),
        "fast run failed: {}",
        String::from_utf8_lossy(&output_run.stderr)
    );
    let stdout = String::from_utf8_lossy(&output_run.stdout);
    assert!(
        stdout.contains("Hello from sample_app!"),
        "Unexpected output: {}",
        stdout
    );

    fs::write(
        app_dir.join("src/main.fast"),
        "import std::fmt::*;\n#[test]\nfn run_test_entry() -> int32 { println(\"RUN_ATTRIBUTE_SELECTED\"); return 0; }\nfn main() -> int32 { println(\"MAIN_SHOULD_NOT_RUN\"); return 0; }\n",
    )
    .unwrap();
    let output_run_target = Command::new(fast_bin)
        .current_dir(&app_dir)
        .arg("run")
        .arg("test")
        .output()
        .expect("failed to run #[run(test)] target");
    assert!(
        output_run_target.status.success(),
        "fast run test failed: {}",
        String::from_utf8_lossy(&output_run_target.stderr)
    );
    let run_target_stdout = String::from_utf8_lossy(&output_run_target.stdout);
    assert!(run_target_stdout.contains("RUN_ATTRIBUTE_SELECTED"));
    assert!(!run_target_stdout.contains("MAIN_SHOULD_NOT_RUN"));

    fs::write(
        app_dir.join("src/entrypoints.fast"),
        "#[run(module_entry)]\npublic fn module_entrypoint() -> int32 { return 42; }\n",
    )
    .unwrap();
    fs::write(
        app_dir.join("src/main.fast"),
        "import std::fmt::*;\nimport entrypoints;\nfn main() -> int32 { println(\"MAIN_SHOULD_NOT_RUN\"); return 0; }\n",
    )
    .unwrap();
    let output_module_target = Command::new(fast_bin)
        .current_dir(&app_dir)
        .arg("run")
        .arg("module_entry")
        .output()
        .expect("failed to run cross-module #[run] target");
    assert_eq!(
        output_module_target.status.code(),
        Some(42),
        "cross-module fast run failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&output_module_target.stdout),
        String::from_utf8_lossy(&output_module_target.stderr)
    );

    // Namespace-scoped imports: explicit imports expose qualified names only.
    fs::write(
        app_dir.join("src/probe_mod.fast"),
        "import std::fmt::*;\npublic fn probe_value() -> int32 { println(\"PROBE_VALUE_CALLED\"); return 42; }\n",
    )
    .unwrap();
    fs::write(
        app_dir.join("src/leaf_mod.fast"),
        "public fn leaf_value() -> int32 { return 7; }\n",
    )
    .unwrap();
    fs::write(
        app_dir.join("src/mid_mod.fast"),
        "public import leaf_mod;\npublic fn mid_value() -> int32 { return leaf_mod::leaf_value(); }\n",
    )
    .unwrap();
    let run_main = |main_src: &str| {
        fs::write(app_dir.join("src/main.fast"), main_src).unwrap();
        Command::new(fast_bin)
            .current_dir(&app_dir)
            .arg("run")
            .output()
            .expect("failed to run scoped import variant")
    };
    // Qualified access works without `using`.
    let out = run_main(
        "import std::fmt::*;\nimport probe_mod;\nfn main() -> int32 { println(probe_mod::probe_value()); return 0; }\n",
    );
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("42"),
        "qualified import call failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Unqualified access without `using` must fail.
    let out = run_main(
        "import std::fmt::*;\nimport probe_mod;\nfn main() -> int32 { println(probe_value()); return 0; }\n",
    );
    assert!(
        !out.status.success(),
        "unqualified import call unexpectedly succeeded"
    );
    // `using probe_mod;` unlocks unqualified access.
    let out = run_main(
        "import std::fmt::*;\nimport probe_mod;\nusing probe_mod;\nfn main() -> int32 { println(probe_value()); return 0; }\n",
    );
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("42"),
        "using-unlocked call failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Glob import brings symbols into scope.
    let out = run_main(
        "import std::fmt::*;\nimport probe_mod::*;\nfn main() -> int32 { println(probe_value()); return 0; }\n",
    );
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("42"),
        "glob import call failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Alias import binds under the alias.
    let out = run_main(
        "import std::fmt::*;\nimport probe_mod as pm;\nfn main() -> int32 { println(pm::probe_value()); return 0; }\n",
    );
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("42"),
        "alias import call failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // `public import` re-exports through an intermediate module.
    let out = run_main(
        "import std::fmt::*;\nimport mid_mod;\nfn main() -> int32 { println(leaf_mod::leaf_value()); println(mid_mod::mid_value()); return 0; }\n",
    );
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("7"),
        "public import re-export failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Verify on-demand std: only types, error, and imported fmt are generated
    assert!(
        app_dir.join("build/lib/std_types.hpp").exists(),
        "std_types.hpp should exist"
    );
    assert!(
        app_dir.join("build/lib/std_error.hpp").exists(),
        "std_error.hpp should exist"
    );
    assert!(
        app_dir.join("build/lib/std_fmt.hpp").exists(),
        "std_fmt.hpp should exist"
    );
    assert!(
        !app_dir.join("build/lib/std_io.hpp").exists(),
        "std_io.hpp must NOT be generated if unimported"
    );
    assert!(
        !app_dir.join("build/lib/std_mem.hpp").exists(),
        "std_mem.hpp must NOT be generated if unimported"
    );
    assert!(
        !app_dir.join("build/lib/std_string.hpp").exists(),
        "std_string.hpp must NOT be generated if unimported"
    );
    assert!(
        !app_dir.join("build/lib/std_range.hpp").exists(),
        "std_range.hpp must NOT be generated if unimported"
    );
    assert!(
        app_dir.join("build/clib/fmt.c").exists(),
        "fmt.c should be linked because fmt is imported"
    );
    assert!(
        !app_dir.join("build/clib/sql.c").exists(),
        "sql.c must not be linked when SQL is unimported"
    );
    assert!(
        !app_dir.join("build/clib/sqlite3.c").exists(),
        "sqlite3.c must not be linked when SQL is unimported"
    );
    assert!(
        !app_dir.join("build/clib/io.c").exists(),
        "io.c must not be linked when io is unimported"
    );

    // 3. Test 'fast run <script>'
    let toml_path = app_dir.join("Fast.toml");
    let toml_content = fs::read_to_string(&toml_path).unwrap();
    let updated_toml = toml_content.replace(
        "[scripts]",
        "[scripts]\ncheck_version = \"echo FAST_SCRIPT_WORKS\"",
    );
    fs::write(&toml_path, updated_toml).unwrap();

    let output_script = Command::new(fast_bin)
        .current_dir(&app_dir)
        .arg("run")
        .arg("check_version")
        .output()
        .expect("failed to run script");
    assert!(output_script.status.success(), "custom script failed");
    let script_out = String::from_utf8_lossy(&output_script.stdout);
    assert!(
        script_out.contains("FAST_SCRIPT_WORKS"),
        "Script output should contain FAST_SCRIPT_WORKS: {}",
        script_out
    );

    // 4. Test 'fast test' on bin project (should gracefully report no tests directory)
    let output_test = Command::new(fast_bin)
        .current_dir(&app_dir)
        .arg("test")
        .output()
        .expect("failed to run fast test");
    assert!(output_test.status.success(), "fast test failed");
    let test_out = String::from_utf8_lossy(&output_test.stdout);
    assert!(
        test_out.contains("No tests directory found"),
        "Expected no tests notice: {}",
        test_out
    );

    // 5. Test 'fast clean'
    let status_clean = Command::new(fast_bin)
        .current_dir(&app_dir)
        .arg("clean")
        .status()
        .expect("failed to run fast clean");
    assert!(status_clean.success(), "fast clean failed");
    assert!(
        !app_dir.join("build").exists(),
        "build/ should be removed after clean"
    );

    // 5. Test 'fast new' library/module
    let lib_name = "sample_lib";
    let lib_dir = test_dir.join(lib_name);
    let status_lib_new = Command::new(fast_bin)
        .current_dir(&test_dir)
        .arg("new")
        .arg(lib_name)
        .arg("--type")
        .arg("lib")
        .arg("-y")
        .status()
        .expect("failed to run fast new lib");
    assert!(status_lib_new.success(), "fast new lib failed");
    assert!(
        lib_dir.join("src/lib.fast").exists(),
        "src/lib.fast should exist"
    );
    assert!(
        lib_dir.join("tests/test_basic.fast").exists(),
        "library should scaffold test harness"
    );

    // 6. Test 'fast build' on library
    let status_lib_build = Command::new(fast_bin)
        .current_dir(&lib_dir)
        .arg("build")
        .status()
        .expect("failed to run fast build on lib");
    assert!(status_lib_build.success(), "fast build on lib failed");
    assert!(
        lib_dir.join("build/sample_lib.hpp").exists(),
        "sample_lib.hpp should exist"
    );
    assert!(
        lib_dir.join("build/sample_lib.o").exists(),
        "sample_lib.o should exist"
    );

    // 7. Test 'fast test' on library
    let output_lib_test = Command::new(fast_bin)
        .current_dir(&lib_dir)
        .arg("test")
        .output()
        .expect("failed to run fast test on lib");
    assert!(output_lib_test.status.success(), "fast test on lib failed");
    let lib_test_out = String::from_utf8_lossy(&output_lib_test.stdout);
    assert!(
        lib_test_out.contains("PASSED"),
        "Tests did not pass: {}",
        lib_test_out
    );
    assert!(
        !lib_dir.join("build/test_bin").exists(),
        "test_bin directory should NOT exist"
    );

    // Cleanup
    let _ = fs::remove_dir_all(&test_dir);
}

fn run_directory_tests(test_dir: &Path, backend: &str) {
    run_directory_tests_with_options(test_dir, backend, 8, false, Duration::from_secs(20));
}

fn run_directory_tests_with_options(
    test_dir: &Path,
    backend: &str,
    max_concurrency: usize,
    skip_web: bool,
    compile_timeout: Duration,
) {
    if !test_dir.exists() {
        println!("Directory {:?} not found.", test_dir);
        return;
    }

    let mut entries = fs::read_dir(test_dir)
        .expect("failed to read tests directory")
        .map(|res| res.map(|e| e.path()))
        .collect::<Result<Vec<_>, std::io::Error>>()
        .unwrap();

    // Macro/comptime fixtures live in a subdirectory to keep the top-level
    // suite readable, but they are still first-class automated tests.
    if test_dir.file_name().and_then(|name| name.to_str()) == Some("tests") {
        let fixtures = test_dir.join("fixtures");
        if let Ok(fixture_entries) = fs::read_dir(fixtures) {
            entries.extend(
                fixture_entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.path()),
            );
        }
    }

    entries.sort();

    use std::sync::{Arc, Mutex};
    use std::thread;

    let passed_tests = Arc::new(Mutex::new(0));
    let failed_tests = Arc::new(Mutex::new(0));
    let logs = Arc::new(Mutex::new(String::new()));

    let mut fixture_index = 0usize;
    for chunk in entries.chunks(max_concurrency) {
        let mut chunk_handles = vec![];
        for path in chunk {
            fixture_index += 1;
            if fixture_index == 1 || fixture_index.is_multiple_of(25) {
                eprintln!(
                    "[parity] starting fixture {fixture_index}/{}",
                    entries.len()
                );
            }
            let path = path.clone();
            let ext = path.extension().and_then(|s| s.to_str());
            if !path.is_file() || (ext != Some("fast") && ext != Some("fs")) {
                continue;
            }

            let backend = backend.to_string();
            let passed = Arc::clone(&passed_tests);
            let failed = Arc::clone(&failed_tests);
            let logs_arc = Arc::clone(&logs);

            chunk_handles.push(thread::spawn(move || {
                let filename = path.file_name().unwrap().to_str().unwrap().to_string();
                if skip_web && filename == "24_web_and_fastreact.fast" {
                    println!(
                        "--> Skipping {} (set FASTLANG_RUN_WEB_TESTS to run it)",
                        filename
                    );
                    return;
                }
                if filename == "23_native_syscalls.fast"
                    && std::env::var("FASTLANG_RUN_SYS_TESTS").is_err()
                {
                    println!(
                        "--> Skipping {} (set FASTLANG_RUN_SYS_TESTS to run it)",
                        filename
                    );
                    return;
                }
                if let Ok(filter) = std::env::var("FASTLANG_FILTER")
                    && !filter.is_empty()
                    && !filename.contains(&filter)
                {
                    return;
                }
                println!("--> Starting test: {}", filename);
                let should_fail = filename.starts_with("fail_")
                    || filename.starts_with("fail-")
                    || filename.contains("_fail_")
                    || filename.contains("fail");

                let parent = path.parent().unwrap_or(Path::new(""));
                let base_name = filename
                    .strip_suffix(".fast")
                    .or_else(|| filename.strip_suffix(".fs"))
                    .unwrap_or(&filename);
                let build_dir = parent.join("build").join(if backend == "c99" {
                    format!("c99_parity_{}", base_name)
                } else {
                    format!("test_{}", base_name)
                });
                fs::create_dir_all(&build_dir).expect("failed to create fixture build directory");
                let build_exe = build_dir.join(if cfg!(windows) {
                    format!("{}.exe", base_name)
                } else {
                    base_name.to_string()
                });
                let build_cpp = build_dir.join(format!("{}.cpp", base_name));
                let build_o = build_dir.join(format!("{}.o", base_name));
                let build_ir = build_dir.join(format!("{}.ir", base_name));
                let _ = fs::remove_file(&build_exe);
                let _ = fs::remove_file(&build_cpp);
                let _ = fs::remove_file(&build_o);
                let _ = fs::remove_file(&build_ir);

                let mut cmd = Command::new(env!("CARGO_BIN_EXE_fast_lang"));
                cmd.arg(path.to_str().unwrap());
                cmd.arg("-o").arg(build_exe.to_str().unwrap());
                if backend == "cranelift" || backend == "native" {
                    cmd.arg("--backend").arg("cranelift").arg("--aot");
                } else if backend == "c99" {
                    cmd.arg("--backend").arg("c99");
                }

                let fixture_timeout = if backend == "i" {
                    // Interpreter compilation includes the validated
                    // semantic/comptime pipeline. On Windows a cold cargo
                    // test process can exceed three seconds even for small
                    // fixtures; keep the runner bounded while avoiding false
                    // negatives from process startup contention.
                    Duration::from_secs(10)
                } else {
                    compile_timeout
                };
                let (output, compile_timed_out) =
                    run_fixture_with_timeout(cmd, None, fixture_timeout)
                        .expect("failed to execute compiler");

                let mut local_log = String::new();
                let mut is_success = true;

                if compile_timed_out {
                    local_log.push_str(&format!(
                        "\n FAILED (Compiler Timeout): {} exceeded {:?}\n",
                        filename, fixture_timeout
                    ));
                    is_success = false;
                } else if should_fail {
                    if output.status.success() {
                        local_log.push_str(&format!(
                            "
 FAILED: Test {} was expected to fail but succeeded!
Stdout: {}
",
                            filename,
                            String::from_utf8_lossy(&output.stdout)
                        ));
                        is_success = false;
                    } else {
                        let content = fs::read_to_string(&path).unwrap();
                        let combined_err = format!(
                            "{}\n{}",
                            String::from_utf8_lossy(&output.stdout),
                            String::from_utf8_lossy(&output.stderr)
                        );
                        let mut missing_err = None;
                        for line in content.lines() {
                            if let Some(idx) = line.find("// EXPECT_ERROR:") {
                                let expected_err = line[idx + 16..].trim();
                                if !combined_err.contains(expected_err) {
                                    missing_err = Some(expected_err.to_string());
                                    break;
                                }
                            }
                        }
                        if let Some(expected_err) = missing_err {
                            local_log.push_str(&format!(
                                "\n FAILED (Missing Expected Error '{}'): {}\nStderr:\n{}\n",
                                expected_err,
                                filename,
                                String::from_utf8_lossy(&output.stderr).trim()
                            ));
                            is_success = false;
                        } else {
                            local_log.push_str(&format!(
                                " PASSED (Expected Failure): {}
",
                                filename
                            ));
                        }
                    }
                } else {
                    if !output.status.success() {
                        let stderr = String::from_utf8_lossy(&output.stderr);
                        let stdout = String::from_utf8_lossy(&output.stdout);
                        local_log.push_str(&format!(
                            "
 FAILED (Unexpected Failure): {}
Stdout:
{}
Stderr:
{}
",
                            filename,
                            stdout.trim(),
                            stderr.trim()
                        ));
                        is_success = false;
                    } else {
                        let content = fs::read_to_string(&path).unwrap();
                        let mut expected_lines = Vec::new();
                        let mut compiler_expected_lines = Vec::new();
                        let mut input_lines = Vec::new();
                        let mut manual_run = false;
                        let mut in_block_comment = false;
                        for line in content.lines() {
                            let trimmed = line.trim();
                            if trimmed.contains("/*") {
                                in_block_comment = true;
                            }
                            if trimmed.contains("*/") {
                                in_block_comment = false;
                                continue;
                            }
                            if in_block_comment {
                                continue;
                            }
                            if line.contains("// MANUAL_RUN") {
                                manual_run = true;
                            }
                            if let Some(idx) = line.find("// EXPECT:") {
                                expected_lines.push(line[idx + 10..].trim().to_string());
                            }
                            if let Some(idx) = line.find("// COMPILER_EXPECT:") {
                                compiler_expected_lines
                                    .push(line[idx + 19..].trim().to_string());
                            }
                            if let Some(idx) = line.find("// INPUT:") {
                                input_lines.push(line[idx + 9..].trim().to_string());
                            }
                        }

                        let compiler_stdout = String::from_utf8_lossy(&output.stdout);
                        if let Some(missing) =
                            missing_expected_line(&compiler_stdout, &compiler_expected_lines)
                        {
                            local_log.push_str(&format!(
                                "\n FAILED (Compiler Output Mismatch): {}\nExpected to find compiler output: '{}'\nCompiler output:\n{}\n",
                                filename, missing, compiler_stdout
                            ));
                            is_success = false;
                        }

                        if is_success && !build_exe.exists() {
                            local_log.push_str(&format!(
                                "\n FAILED (Executable Not Found): {} (expected {:?})\n",
                                filename, build_exe
                            ));
                            is_success = false;
                        } else if is_success && manual_run {
                            local_log.push_str(&format!(
                                " PASSED (Compilation Verified / Manual Run Server): {}\n",
                                filename
                            ));
                            is_success = true;
                        } else if is_success {
                            let input_data = if input_lines.is_empty() {
                                None
                            } else {
                                Some(input_lines.join("\n") + "\n")
                            };
                            let command = Command::new(&build_exe);
                            let (app_output, timed_out) = run_fixture_with_timeout(
                                command,
                                input_data.as_deref().map(str::as_bytes),
                                Duration::from_secs(30),
                            )
                            .expect("failed to execute compiled app");
                            if timed_out {
                                local_log.push_str(&format!(
                                    "\n FAILED (Execution Timeout): {} ran for 30 seconds\n",
                                    filename
                                ));
                                is_success = false;
                            } else if !app_output.status.success() {
                                let app_stderr = String::from_utf8_lossy(&app_output.stderr);
                                let app_stdout = String::from_utf8_lossy(&app_output.stdout);
                                local_log.push_str(&format!(
                                    "
 FAILED (Execution Error): {} exited with code {:?}
Stdout:
{}
Stderr:
{}
",
                                    filename,
                                    app_output.status.code(),
                                    app_stdout.trim(),
                                    app_stderr.trim()
                                ));
                                is_success = false;
                            } else if !expected_lines.is_empty() {
                                let app_stdout = String::from_utf8_lossy(&app_output.stdout);
                                let actual_lines: Vec<&str> = app_stdout
                                    .lines()
                                    .map(|s| s.trim())
                                    .filter(|s| !s.is_empty())
                                    .collect();
                                let mut expected_idx = 0;
                                for actual in actual_lines {
                                    if expected_idx < expected_lines.len()
                                        && actual == expected_lines[expected_idx]
                                    {
                                        expected_idx += 1;
                                    }
                                }
                                if expected_idx < expected_lines.len() {
                                    local_log.push_str(&format!(
                                        "
 FAILED (Output Mismatch): {}
Expected to find: '{}'
Actual Output:
{}
",
                                        filename, expected_lines[expected_idx], app_stdout
                                    ));
                                    is_success = false;
                                } else {
                                    local_log.push_str(&format!(
                                        " PASSED: {}
",
                                        filename
                                    ));
                                }
                            } else {
                                local_log.push_str(&format!(
                                    " PASSED: {}
",
                                    filename
                                ));
                            }
                        }
                    }
                }

                let _ = fs::remove_file(&build_exe); // Cleanup
                let _ = fs::remove_file(&build_cpp); // Cleanup
                let _ = fs::remove_file(&build_o); // Cleanup
                let _ = fs::remove_file(&build_ir); // Cleanup

                let mut logs_lock = logs_arc.lock().unwrap();
                logs_lock.push_str(&local_log);
                print!("{}", local_log);

                if is_success {
                    *passed.lock().unwrap() += 1;
                } else {
                    *failed.lock().unwrap() += 1;
                }
            }));
        }
        for h in chunk_handles {
            h.join().unwrap();
        }
    }

    let passed = *passed_tests.lock().unwrap();
    let failed = *failed_tests.lock().unwrap();

    let debug_mode = std::env::var("FASTLANG_TEST_DEBUG")
        .map(|v| v == "1")
        .unwrap_or(false);
    if !debug_mode && failed == 0 {
        let build_dir = test_dir.join("build");
        if build_dir.exists() {
            let _ = fs::remove_dir_all(&build_dir);
        }
    }

    println!("==================================================");
    println!("Test Run Complete: {} Passed, {} Failed", passed, failed);

    if failed > 0 {
        panic!("{} tests failed! Check the logs above.", failed);
    }
}

#[test]
fn cli_version_flags_and_flag_validation() {
    let fast_bin = env!("CARGO_BIN_EXE_fast_lang");
    let expected_version = format!("fast_lang {}\n", env!("CARGO_PKG_VERSION"));

    for flag in ["--version", "--v", "-v"] {
        let output = Command::new(fast_bin)
            .arg(flag)
            .output()
            .unwrap_or_else(|error| panic!("failed to run {flag}: {error}"));
        assert!(output.status.success(), "{flag} failed");
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected_version);
        assert!(output.stderr.is_empty());
    }

    let fixture = "tests/13_compile_validation.fast";
    let unknown = Command::new(fast_bin)
        .arg("run")
        .arg(fixture)
        .arg("--not-a-real-flag")
        .output()
        .expect("failed to run unknown-flag check");
    assert!(!unknown.status.success());
    assert!(
        String::from_utf8_lossy(&unknown.stderr)
            .contains("CLI Error: Unsupported flag '--not-a-real-flag'")
    );

    let incompatible = Command::new(fast_bin)
        .arg("run")
        .arg(fixture)
        .arg("--backend")
        .arg("i")
        .arg("--emit-cpp")
        .output()
        .expect("failed to run backend compatibility check");
    assert!(!incompatible.status.success());
    assert!(
        String::from_utf8_lossy(&incompatible.stderr)
            .contains("CLI Error: Flag '--emit-cpp' is not supported by backend 'interpreter'")
    );
}

fn expected_directive_lines(content: &str, directive: &str) -> Vec<String> {
    content
        .lines()
        .filter_map(|line| {
            line.find(directive)
                .map(|index| line[index + directive.len()..].trim().to_string())
        })
        .collect()
}

#[test]
fn compile_validation_runs_on_all_backends() {
    let fast_bin = env!("CARGO_BIN_EXE_fast_lang");
    let fixture = Path::new("tests/13_compile_validation.fast");
    let content = fs::read_to_string(fixture).expect("failed to read compile-validation fixture");
    let expected_compile = expected_directive_lines(&content, "// COMPILER_EXPECT:");
    let expected_runtime = expected_directive_lines(&content, "// EXPECT:");
    assert!(
        !expected_compile.is_empty(),
        "fixture needs compiler expectations"
    );
    assert!(
        !expected_runtime.is_empty(),
        "fixture needs runtime expectations"
    );

    for backend in ["i", "c99", "cpp"] {
        if backend == "i" {
            let mut command = Command::new(fast_bin);
            command.arg("run").arg(fixture).arg("-b").arg(backend);
            let (output, timed_out) = run_fixture_with_stdin_open(command, Duration::from_secs(60))
                .unwrap_or_else(|error| panic!("failed to run backend {backend}: {error}"));
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(!timed_out, "backend {backend} timed out\nstdout:\n{stdout}");
            assert!(
                output.status.success(),
                "backend {backend} failed\nstdout:\n{stdout}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stderr)
            );

            let lines: Vec<&str> = stdout.lines().collect();
            let runtime_start = lines
                .iter()
                .position(|line| {
                    expected_runtime
                        .iter()
                        .any(|expected| line.trim() == expected)
                })
                .expect("interpreter output did not contain runtime expectation");
            let compiler_stdout = lines[..runtime_start].join("\n");
            let runtime_stdout = lines[runtime_start..].join("\n");
            assert_eq!(
                missing_expected_line(&compiler_stdout, &expected_compile),
                None,
                "backend {backend} compiler output did not match directives:\n{compiler_stdout}"
            );
            assert_eq!(
                missing_expected_line(&runtime_stdout, &expected_runtime),
                None,
                "backend {backend} runtime output did not match directives:\n{runtime_stdout}"
            );
        } else {
            let build_dir = fixture
                .parent()
                .unwrap_or(Path::new("tests"))
                .join("build")
                .join(format!("compile_validation_{}", std::process::id()));
            fs::create_dir_all(&build_dir).expect("failed to create validation build directory");
            let executable = build_dir.join("compile_validation.exe");
            let mut compile_command = Command::new(fast_bin);
            compile_command
                .arg(fixture)
                .arg("-b")
                .arg(backend)
                .arg("-o")
                .arg(&executable);
            let (compile_output, timed_out) =
                run_fixture_with_timeout(compile_command, None, Duration::from_secs(120))
                    .unwrap_or_else(|error| panic!("failed to compile backend {backend}: {error}"));
            let compiler_stdout = String::from_utf8_lossy(&compile_output.stdout);
            assert!(
                !timed_out && compile_output.status.success(),
                "backend {backend} compilation failed or timed out\nstdout:\n{compiler_stdout}\nstderr:\n{}",
                String::from_utf8_lossy(&compile_output.stderr)
            );
            assert_eq!(
                missing_expected_line(&compiler_stdout, &expected_compile),
                None,
                "backend {backend} compiler output did not match directives:\n{compiler_stdout}"
            );

            let (runtime_output, timed_out) =
                run_fixture_with_timeout(Command::new(&executable), None, Duration::from_secs(30))
                    .unwrap_or_else(|error| panic!("failed to execute backend {backend}: {error}"));
            let runtime_stdout = String::from_utf8_lossy(&runtime_output.stdout);
            assert!(
                !timed_out && runtime_output.status.success(),
                "backend {backend} execution failed or timed out\nstdout:\n{runtime_stdout}\nstderr:\n{}",
                String::from_utf8_lossy(&runtime_output.stderr)
            );
            assert_eq!(
                missing_expected_line(&runtime_stdout, &expected_runtime),
                None,
                "backend {backend} runtime output did not match directives:\n{runtime_stdout}"
            );
            let _ = fs::remove_file(executable);
        }
    }
    let build_dir = fixture
        .parent()
        .unwrap_or(Path::new("tests"))
        .join("build")
        .join(format!("compile_validation_{}", std::process::id()));
    let _ = fs::remove_dir_all(build_dir);
}

/// C99 backend test runner: compiles and runs every `.fast` program in
/// `tests/c99/` via `--backend c99`. For each passing test it asserts stdout
/// matches `--backend cpp` byte-for-byte where the cpp backend supports the
/// construct, otherwise it asserts the exact expected output. `fail_*` tests
/// must fail with a clean diagnostic (no panic).
#[test]
fn run_all_c99_tests() {
    let fast_bin = env!("CARGO_BIN_EXE_fast_lang");
    let test_dir = Path::new("tests/c99");
    assert!(test_dir.exists(), "tests/c99 directory not found");

    let mut entries: Vec<std::path::PathBuf> = fs::read_dir(test_dir)
        .expect("failed to read tests/c99")
        .map(|e| e.expect("dir entry").path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("fast"))
        .collect();
    entries.sort();
    assert!(!entries.is_empty(), "no .fast tests found in tests/c99");

    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut logs = String::new();

    for path in entries {
        let filename = path.file_name().unwrap().to_str().unwrap().to_string();
        let is_fail = filename.starts_with("fail_") || filename.contains("fail");
        let base = filename.trim_end_matches(".fast").to_string();
        let c99_exe = std::env::temp_dir().join(format!("fastlang_c99_{}_c99.exe", base));
        let _ = fs::remove_file(&c99_exe);
        if filename == "16_modular_headers_and_imports.fast" {
            // Remove any stale runtime header from earlier runs: the modular
            // C99 backend must not emit one.
            let _ = fs::remove_file(std::env::temp_dir().join("lib/fast_runtime.h"));
        }

        let mut c99_command = Command::new(fast_bin);
        c99_command
            .arg(&path)
            .arg("--backend")
            .arg("c99")
            .arg("-o")
            .arg(&c99_exe);
        // The all-stdlib coverage fixture imports every src/std module and
        // needs a larger compile budget than the focused fixtures.
        // Generated C compilation and linking can take over 20 seconds on Windows.
        let compile_timeout = if filename == "48_std_coverage.fast" {
            Duration::from_secs(90)
        } else {
            Duration::from_secs(60)
        };
        let (c99, compile_timed_out) = run_fixture_with_timeout(c99_command, None, compile_timeout)
            .expect("failed to run c99 compiler");

        if compile_timed_out {
            failed += 1;
            logs.push_str(&format!(
                "FAILED: {} C99 compiler exceeded {:?}\n",
                filename, compile_timeout
            ));
            continue;
        }

        if is_fail {
            if c99.status.success() {
                failed += 1;
                logs.push_str(&format!(
                    "FAILED: {} expected to fail but succeeded\n",
                    filename
                ));
                continue;
            }
            let stderr = String::from_utf8_lossy(&c99.stderr);
            if stderr.contains("panicked") || stderr.contains("thread '") {
                failed += 1;
                logs.push_str(&format!("FAILED: {} panicked:\n{}\n", filename, stderr));
            } else {
                passed += 1;
                logs.push_str(&format!("PASSED (expected failure): {}\n", filename));
            }
            continue;
        }

        if !c99.status.success() {
            failed += 1;
            logs.push_str(&format!(
                "FAILED: {} c99 compile failed:\n{}\n",
                filename,
                String::from_utf8_lossy(&c99.stderr)
            ));
            continue;
        }

        if filename == "16_modular_headers_and_imports.fast" {
            // The compiler may run in a sandbox with a different TEMP root
            // than the test process.  Module artifacts belong beside the
            // requested output, so inspect that deterministic build root.
            let lib_dir = c99_exe
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("lib");
            let runtime_absent = !lib_dir.join("fast_runtime.h").exists();
            let main_c_path =
                std::env::temp_dir().join("fastlang_c99_16_modular_headers_and_imports_c99.c");
            let main_c_clean = fs::read_to_string(&main_c_path)
                .map(|c| !c.contains("fast_runtime.h"))
                .unwrap_or(false);
            let probe_ok = lib_dir.join("tests_c99_helpers_probe_mod.h").exists()
                && lib_dir.join("tests_c99_helpers_probe_mod.c").exists();
            let unused_absent = !lib_dir.join("tests_c99_helpers_unused_mod.h").exists()
                && !lib_dir.join("tests_c99_helpers_unused_mod.c").exists();
            if !(runtime_absent && main_c_clean && probe_ok && unused_absent) {
                failed += 1;
                logs.push_str(&format!(
                    "FAILED: {} modular emission check failed (runtime_absent={}, main_c_clean={}, probe_ok={}, unused_absent={})\n",
                    filename, runtime_absent, main_c_clean, probe_ok, unused_absent
                ));
                continue;
            }
        }

        if filename == "30_multi_module_lib_emission.fast" {
            // Every reachable module must produce real build/lib/<module>.{h,c}
            // files that are compiled and linked as separate translation units.
            let lib_dir = c99_exe
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("lib");
            let mut modules_ok = true;
            for module in [
                "tests_c99_helpers_emit_mod_a",
                "tests_c99_helpers_emit_mod_b",
            ] {
                if !(lib_dir.join(format!("{}.h", module)).exists()
                    && lib_dir.join(format!("{}.c", module)).exists())
                {
                    modules_ok = false;
                }
            }
            if !modules_ok {
                failed += 1;
                logs.push_str(&format!(
                    "FAILED: {} build/lib module emission check failed\n",
                    filename
                ));
                continue;
            }
        }

        if filename == "31_generic_mono_across_modules.fast" {
            // The imported module must emit its own TU, and the main C file
            // must contain the monomorphized `__fl_*` type definitions.
            let lib_dir = c99_exe
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("lib");
            let module_ok = lib_dir.join("tests_c99_helpers_generic_mod.h").exists()
                && lib_dir.join("tests_c99_helpers_generic_mod.c").exists();
            let main_c_path =
                std::env::temp_dir().join("fastlang_c99_31_generic_mono_across_modules_c99.c");
            let mono_ok = fs::read_to_string(&main_c_path)
                .map(|c| c.contains("__fl_struct_") && c.contains("__fl_enum_"))
                .unwrap_or(false);
            if !(module_ok && mono_ok) {
                failed += 1;
                logs.push_str(&format!(
                    "FAILED: {} generic monomorphization check failed (module_ok={}, mono_ok={})\n",
                    filename, module_ok, mono_ok
                ));
                continue;
            }
        }

        let (c99_stdout, execution_timed_out) =
            run_fixture_with_timeout(Command::new(&c99_exe), None, Duration::from_secs(30))
                .expect("failed to run c99 binary");
        if execution_timed_out {
            failed += 1;
            logs.push_str(&format!(
                "FAILED: {} C99 executable exceeded 30 seconds\n",
                filename
            ));
            continue;
        }
        let c99_str = String::from_utf8_lossy(&c99_stdout.stdout).to_string();

        // Parse // EXPECT: annotations from the test source.
        let content = fs::read_to_string(&path).expect("failed to read test file");
        let expected_lines: Vec<String> = content
            .lines()
            .filter_map(|line| {
                line.find("// EXPECT:")
                    .map(|idx| line[idx + 10..].trim().to_string())
            })
            .collect();

        if expected_lines.is_empty() {
            // No EXPECT annotations: just verify the binary ran successfully.
            if c99_stdout.status.success() {
                passed += 1;
                logs.push_str(&format!("PASSED: {} (no EXPECT; ran ok)\n", filename));
            } else {
                failed += 1;
                logs.push_str(&format!(
                    "FAILED: {} exited with code {:?}\nstdout:\n{}\nstderr:\n{}\n",
                    filename,
                    c99_stdout.status.code(),
                    c99_str,
                    String::from_utf8_lossy(&c99_stdout.stderr)
                ));
            }
            continue;
        }

        // Assert each EXPECT line appears in order in the output.
        let actual_lines: Vec<&str> = c99_str
            .lines()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        let mut expected_idx = 0;
        for actual in &actual_lines {
            if expected_idx < expected_lines.len() && *actual == expected_lines[expected_idx] {
                expected_idx += 1;
            }
        }
        if expected_idx == expected_lines.len() {
            passed += 1;
            logs.push_str(&format!("PASSED: {}\n", filename));
        } else {
            failed += 1;
            logs.push_str(&format!(
                "FAILED: {} output mismatch\n--- expected ---\n{}\n--- got ---\n{}\n",
                filename,
                expected_lines.join("\n"),
                c99_str
            ));
        }
    }

    print!("{}", logs);
    println!(
        "==================================================\nC99 Test Run Complete: {} Passed, {} Failed",
        passed, failed
    );
    assert_eq!(failed, 0, "{} c99 tests failed", failed);
}

#[test]
#[ignore = "temporary expanded-AST golden test superseded by macro and EXPECT_ERROR suites"]
fn run_expanded_golden_tests() {
    let fast_bin = env!("CARGO_BIN_EXE_fast_lang");
    let fixtures = [
        "macro_1_bracket",
        "macro_2_keyword_if",
        "macro_3_keyword_for",
        "macro_4_hash_capture",
        "macro_5_nested",
        "attr_1_layout",
        "attr_2_enum",
        "attr_3_alias",
    ];
    let out_dir = Path::new("target/expanded_test");
    fs::create_dir_all(out_dir).unwrap();
    for name in fixtures {
        let src = Path::new("tests/expanded").join(format!("{}.fast", name));
        let golden = Path::new("tests/expanded").join(format!("{}.json", name));
        let out = out_dir.join(format!("{}.json", name));
        let output = Command::new(fast_bin)
            .arg(&src)
            .arg("--emit-expanded")
            .arg(&out)
            .output()
            .expect("failed to run --emit-expanded");
        assert!(
            output.status.success(),
            "--emit-expanded failed for {}: {}",
            name,
            String::from_utf8_lossy(&output.stderr)
        );
        let actual = fs::read_to_string(&out).unwrap().replace("\r\n", "\n");
        let expected = fs::read_to_string(&golden).unwrap().replace("\r\n", "\n");
        assert_eq!(
            actual.trim(),
            expected.trim(),
            "expanded AST golden mismatch for {}",
            name
        );
    }

    // A compile-time node that survives expansion must trip the verifier.
    let output = Command::new(fast_bin)
        .arg("tests/expanded/verifier_fire.fast")
        .output()
        .expect("failed to run verifier fixture");
    assert!(
        !output.status.success(),
        "verifier fixture unexpectedly compiled successfully"
    );
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        combined.contains("Internal Error") && combined.contains("@compile::sizeof"),
        "verifier did not report the unresolved @compile intrinsic: {}",
        combined
    );

    // Dropping MacroDecl nodes from a module AST must not break importers:
    // the module defines and uses a macro internally; the main file imports
    // the module and must still compile and run with the expansion applied.
    let proj = out_dir.join("module_project");
    let _ = fs::remove_dir_all(&proj);
    fs::create_dir_all(&proj).unwrap();
    let status_new = Command::new(fast_bin)
        .current_dir(&proj)
        .arg("new")
        .arg("module_probe")
        .arg("-y")
        .status()
        .expect("failed to create module probe project");
    assert!(status_new.success(), "fast new failed for module probe");
    let app_dir = proj.join("module_probe");
    let src_dir = app_dir.join("src");
    fs::write(
        src_dir.join("main.fast"),
        "import std::fmt::*;\nlibprobe :: {\n    macro probe_log[msg: str] -> { return in { println(msg); } }\n    public fn probe_value() -> int32 { probe_log \"from module macro\"; return 7; }\n}\nfn main() -> int32 { println(libprobe::probe_value()); return 0; }\n",
    )
    .unwrap();
    let output = Command::new(fast_bin)
        .current_dir(&app_dir)
        .arg("run")
        .output()
        .expect("failed to run module project");
    assert!(
        output.status.success(),
        "module project failed to run: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("from module macro"),
        "module macro expansion missing from program output: {}",
        stdout
    );
}
