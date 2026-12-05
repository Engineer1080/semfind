use anyhow::{Context, Result, ensure};
use semfind_core::{Category, Distro, Hit, HitLocation};
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

fn cli(index: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_semfind"));
    command
        .arg("--index-dir")
        .arg(index)
        .env("LC_ALL", "C")
        .env("XDG_CONFIG_HOME", index.with_file_name("config"))
        .env_remove("XDG_CURRENT_DESKTOP")
        .env_remove("XDG_SESSION_DESKTOP")
        .env_remove("DESKTOP_SESSION")
        .env_remove("SEMFIND_NO_GPU_HINT")
        .env_remove("SEMFIND_DAEMON_IDLE_SECONDS");
    command
}

fn success(output: Output) -> Result<Vec<u8>> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

fn has_init_hint(output: &Output) -> bool {
    String::from_utf8_lossy(&output.stderr).contains("Run `semfind init`")
}

#[cfg(target_os = "linux")]
#[test]
fn gpu_setup_registers_only_verified_runtimes() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir()?;
    let python = temp.path().join("python-fixture");
    fs::write(
        &python,
        r#"#!/bin/sh
case "$2:$3" in
    -m:venv)
        mkdir -p "$4/bin"
        ln -s "$0" "$4/bin/python"
        ;;
    -m:pip) exit 0 ;;
    -c:*) [ "$4" = CUDAExecutionProvider ] && [ "$VERIFY" = yes ] ;;
    *) exit 2 ;;
esac
"#,
    )?;
    fs::set_permissions(&python, fs::Permissions::from_mode(0o700))?;
    let index = temp.path().join("index");
    let data = temp.path().join("data");
    let runtime = data.join("semfind/runtime");
    let setup = |verify| {
        let mut command = cli(&index);
        command
            .env("XDG_DATA_HOME", &data)
            .env("VERIFY", verify)
            .arg("--python")
            .arg(&python)
            .args(["setup-gpu", "cuda"]);
        command
    };
    assert_eq!(setup("no").output()?.status.code(), Some(1));
    assert_eq!(fs::read_dir(&runtime)?.count(), 0);
    let destination = runtime.join("cuda");
    success(setup("yes").output()?)?;
    let environment = fs::read_link(&destination)?;
    assert!(destination.join("bin/python").is_file());
    success(setup("yes").output()?)?;
    assert_eq!(fs::read_link(&destination)?, environment);
    assert_eq!(fs::read_dir(&runtime)?.count(), 2);
    assert!(!index.exists());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn status_detects_bundled_granite_in_a_fresh_profile() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let prefix = temp.path().join("app");
    let bin = prefix.join("bin");
    let bundled = prefix.join("share/semfind/model/granite-97m-r2");
    let data = temp.path().join("data");
    fs::create_dir_all(&bin)?;
    fs::create_dir_all(&bundled)?;
    let executable = bin.join("semfind");
    fs::copy(env!("CARGO_BIN_EXE_semfind"), &executable)?;

    let status = |options: &[&str]| -> Result<serde_json::Value> {
        let output = Command::new(&executable)
            .env("XDG_DATA_HOME", &data)
            .env("XDG_CONFIG_HOME", temp.path().join("config"))
            .env("SEMFIND_INDEX_DIR", temp.path().join("index"))
            .env_remove("SEMFIND_MODEL_DIR")
            .env_remove("SEMFIND_MODEL")
            .args(options)
            .args(["status", "--json"])
            .output()?;
        Ok(serde_json::from_slice(&success(output)?)?)
    };

    fs::write(bundled.join("model.onnx"), "")?;
    assert_eq!(status(&[])?["model_files_present"], false);
    fs::write(bundled.join("tokenizer.json"), "")?;
    let default = status(&[])?;
    assert_eq!(default["model_files_present"], true);
    assert_eq!(default["model_name"], "Granite 97M Multilingual R2");
    assert_eq!(
        status(&["--model", "e5-small"])?["model_files_present"],
        false
    );
    Ok(())
}

#[test]
fn status_json_and_usage_exit_codes() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let index = temp.path().join("index");
    let model = temp.path().join("model");
    let status_command = || {
        let mut command = cli(&index);
        command
            .arg("--model-dir")
            .arg(&model)
            .args(["status", "--json"]);
        command
    };
    let status_output = status_command().output()?;
    assert_eq!(has_init_hint(&status_output), cfg!(target_os = "linux"));
    let status = success(status_output)?;
    let status: serde_json::Value = serde_json::from_slice(&status)?;
    assert_eq!(status["files"], 0, "{status}");
    assert_eq!(status["commands"], 0, "{status}");
    assert!(status["roots"].as_array().unwrap().is_empty());
    assert_eq!(status["model_files_present"], false);
    fs::create_dir(&model)?;
    fs::write(model.join("model.onnx"), "")?;
    fs::write(model.join("tokenizer.json"), "")?;
    let status: serde_json::Value = serde_json::from_slice(&success(status_command().output()?)?)?;
    assert_eq!(status["model_files_present"], true);
    let search = cli(&index).args(["missing", "--json"]).output()?;
    assert_eq!(has_init_hint(&search), cfg!(target_os = "linux"));
    assert_eq!(
        serde_json::from_slice::<Vec<Hit>>(&success(search)?)?.len(),
        0
    );
    assert_eq!(cli(&index).output()?.status.code(), Some(2));
    assert_eq!(
        cli(&index)
            .args(["index", "--caption-images"])
            .output()?
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        cli(&index).args(["search"]).output()?.status.code(),
        Some(2)
    );
    assert_eq!(
        cli(&index)
            .args(["unindex", "missing"])
            .output()?
            .status
            .code(),
        Some(1)
    );
    Ok(())
}

#[test]
fn daemon_idle_seconds_defaults_to_fifteen_minutes_and_accepts_positive_overrides() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let index = temp.path().join("index");
    let help = String::from_utf8(success(cli(&index).arg("--help").output()?)?)?;
    assert!(help.contains("--daemon-idle-seconds <SECONDS>"));
    assert!(help.contains("SEMFIND_DAEMON_IDLE_SECONDS"));
    assert!(help.contains("[default: 900]"));
    let invalid = cli(&index)
        .env("SEMFIND_DAEMON_IDLE_SECONDS", "0")
        .args(["status", "--json"])
        .output()?;
    assert_eq!(invalid.status.code(), Some(2));
    let override_env = cli(&index)
        .env("SEMFIND_DAEMON_IDLE_SECONDS", "120")
        .args(["search", "missing", "--daemon-idle-seconds", "1", "--json"])
        .output()?;
    assert_eq!(
        serde_json::from_slice::<Vec<Hit>>(&success(override_env)?)?.len(),
        0
    );
    Ok(())
}

#[test]
fn config_saves_shows_and_resets_the_timeout_without_opening_the_index() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let index = temp.path().join("index");
    let home_config = temp.path().join(".config/semfind/daemon-idle-seconds");
    let xdg_config = temp.path().join("config/semfind/daemon-idle-seconds");
    let config = || {
        let mut command = cli(&index);
        command
            .env("HOME", temp.path())
            .args(["config", "daemon-idle-seconds"]);
        command
    };
    assert_eq!(success(config().output()?)?, b"900\n");
    assert_eq!(success(config().arg("300").output()?)?, b"300\n");
    assert_eq!(fs::read(&xdg_config)?, b"300\n");
    let overridden = config()
        .env("SEMFIND_DAEMON_IDLE_SECONDS", "120")
        .output()?;
    assert_eq!(success(overridden)?, b"300\n");
    assert_eq!(config().arg("0").output()?.status.code(), Some(2));
    assert_eq!(success(config().output()?)?, b"300\n");
    assert_eq!(success(config().arg("--reset").output()?)?, b"900\n");
    assert!(!xdg_config.exists());
    assert_eq!(success(config().output()?)?, b"900\n");

    assert_eq!(
        success(config().env_remove("XDG_CONFIG_HOME").arg("120").output()?)?,
        b"120\n"
    );
    assert_eq!(fs::read(&home_config)?, b"120\n");
    assert_eq!(
        success(config().env("XDG_CONFIG_HOME", "relative").output()?)?,
        b"120\n"
    );
    assert!(!index.exists());
    Ok(())
}

#[test]
fn caption_model_can_be_saved_and_overridden_without_changing_the_embedding_model() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let index = temp.path().join("index");
    let config = || {
        let mut command = cli(&index);
        command.args(["config", "caption-model"]);
        command
    };
    assert_eq!(success(config().output()?)?, b"florence-2\n");
    assert_eq!(
        success(config().arg("florence-2-large").output()?)?,
        b"florence-2-large\n"
    );
    assert_eq!(success(config().output()?)?, b"florence-2-large\n");
    assert!(!index.exists());

    let status: serde_json::Value = serde_json::from_slice(&success(
        cli(&index)
            .args(["--caption-model", "florence-2", "status", "--json"])
            .output()?,
    )?)?;
    assert_eq!(status["caption_model"], "florence-2");
    assert_eq!(status["model_name"], "Granite 97M Multilingual R2");
    assert_eq!(status["direct_images"], false);
    Ok(())
}

#[test]
fn semantic_threshold_is_saved_per_builtin_model_and_can_be_reset() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let index = temp.path().join("index");
    let config = |model| {
        let mut command = cli(&index);
        command.env_remove("SEMFIND_MODEL_DIR").args([
            "config",
            "minimum-similarity",
            "--model",
            model,
        ]);
        command
    };
    assert_eq!(success(config("granite-97m").output()?)?, b"default\n");
    assert_eq!(
        success(config("granite-97m").arg("0.72").output()?)?,
        b"0.72\n"
    );
    assert_eq!(
        success(config("gte-multilingual-base").arg("off").output()?)?,
        b"off\n"
    );
    assert_eq!(success(config("granite-97m").output()?)?, b"0.72\n");
    assert_eq!(
        success(config("granite-97m").arg("--reset").output()?)?,
        b"default\n"
    );
    assert_eq!(
        success(config("gte-multilingual-base").output()?)?,
        b"off\n"
    );
    for value in ["NaN", "inf", "1.01", "-1.01"] {
        assert_eq!(
            config("granite-97m").arg(value).output()?.status.code(),
            Some(2)
        );
    }
    assert_eq!(
        success(config("granite-97m").arg("-0.5").output()?)?,
        b"-0.5\n"
    );
    assert!(!index.exists());
    Ok(())
}

#[test]
fn search_time_is_opt_in_and_preserves_json() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let index = temp.path().join("index");
    let untimed = cli(&index).args(["missing", "--json"]).output()?;
    assert!(!String::from_utf8_lossy(&untimed.stderr).contains("Search time"));
    assert!(!String::from_utf8_lossy(&untimed.stderr).contains("GPU setup instructions"));
    let baseline = success(untimed)?;
    for args in [
        &["missing", "--json", "--time"][..],
        &["search", "missing", "--json", "--time"],
        &["--time", "search", "missing", "--json"],
    ] {
        let result = cli(&index).args(args).output()?;
        let stderr = String::from_utf8_lossy(&result.stderr);
        let duration = stderr
            .lines()
            .find_map(|line| line.strip_prefix("semfind: Search time "))
            .and_then(|value| value.strip_suffix(" ms"))
            .with_context(|| format!("missing search duration in {stderr}"))?
            .parse::<f64>()?;
        assert!(duration.is_finite() && duration >= 0.0);
        assert_eq!(success(result)?, baseline);
    }
    let german = cli(&index)
        .env("LC_ALL", "de_DE.UTF-8")
        .env_remove("LANGUAGE")
        .args(["search", "missing", "--time"])
        .output()?;
    assert!(String::from_utf8_lossy(&german.stderr).contains("semfind: Suchzeit "));
    assert!(success(german)?.is_empty());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn runtime_info_reports_the_effective_embedding_provider() -> Result<()> {
    use semfind_core::{Embedder, Index, InputKind};
    use std::os::unix::fs::PermissionsExt;

    struct Fixture;

    impl Embedder for Fixture {
        fn identity(&self) -> &str {
            "custom-onnx-v1:fixture"
        }

        fn encode(&mut self, _: InputKind, texts: &[String]) -> Result<Vec<Vec<f32>>> {
            Ok(vec![vec![1.0]; texts.len()])
        }
    }

    let temp = tempfile::Builder::new()
        .prefix("semfind-runtime-")
        .tempdir()?;
    let index = temp.path().join("index");
    let root = temp.path().join("notes");
    fs::create_dir(&root)?;
    fs::write(root.join("disk.txt"), "Check available storage.")?;
    Index::open(&index)?.synchronize(Some(&root), &Default::default(), &mut Fixture)?;

    let python = temp.path().join("python-fixture");
    fs::write(
        &python,
        r#"#!/bin/sh
printf '{"identity":"custom-onnx-v1:fixture","provider":"%s"}\n' "$FIXTURE_PROVIDER"
while IFS= read -r request; do
    printf '{"vectors":[[1]],"uses_cpu":%s}\n' "$FIXTURE_USES_CPU"
done
"#,
    )?;
    fs::set_permissions(&python, fs::Permissions::from_mode(0o700))?;

    for (initial, uses_cpu, expected) in [
        ("CUDAExecutionProvider", "false", "CUDAExecutionProvider"),
        ("CUDAExecutionProvider", "true", "CPUExecutionProvider"),
        (
            "MIGraphXExecutionProvider",
            "false",
            "MIGraphXExecutionProvider",
        ),
    ] {
        let result = cli(&index)
            .env_remove("SEMFIND_MODEL")
            .env("FIXTURE_PROVIDER", initial)
            .env("FIXTURE_USES_CPU", uses_cpu)
            .arg("--model-dir")
            .arg(temp.path())
            .arg("--python")
            .arg(&python)
            .args([
                "search",
                "--json",
                "--runtime-info",
                "--category",
                "file",
                "available storage",
            ])
            .output()?;
        let stderr = String::from_utf8(result.stderr.clone())?;
        let hits: Vec<Hit> = serde_json::from_slice(&success(result)?)?;
        assert_eq!(hits[0].title, "disk.txt");
        let record = stderr
            .lines()
            .find_map(|line| line.strip_prefix("semfind: runtime "))
            .with_context(|| format!("missing runtime report in {stderr}"))?;
        let record: serde_json::Value = serde_json::from_str(record)?;
        assert_eq!(record["model"], "custom-onnx-v1:fixture");
        assert_eq!(record["embedding_provider"], expected);
        assert!(record["caption_backend"].is_null());
        assert_eq!(record["cache_hit"], false);
    }
    Ok(())
}

#[test]
fn stdin_search_flushes_each_result_before_eof() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let index = temp.path().join("index");
    let mut child = cli(&index)
        .arg("--python")
        .arg(temp.path().join("missing-python"))
        .args(["search", "--stdin", "--time"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().context("missing stdin pipe")?;
    let stdout = child.stdout.take().context("missing stdout pipe")?;
    let (send, receive) = mpsc::channel();
    let reader = thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    let exchange = (|| -> Result<_> {
        writeln!(input, "first query")?;
        let first = receive.recv_timeout(Duration::from_secs(5))??;
        // Whitespace-only lines produce no records. EOF completes the unterminated query.
        input.write_all(b"\n \t\r\nsecond query")?;
        drop(input);
        let second = receive.recv_timeout(Duration::from_secs(5))??;
        Ok([first, second])
    })();
    let output = child.wait_with_output()?;
    reader.join().expect("stdout reader panicked");
    assert!(receive.try_recv().is_err());
    assert_eq!(
        String::from_utf8_lossy(&output.stderr)
            .matches("semfind: Search time ")
            .count(),
        2
    );
    success(output)?;
    assert_eq!(exchange?, ["[]", "[]"]);
    Ok(())
}

#[test]
fn stdin_search_reports_invalid_input_and_keeps_previous_results() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let index = temp.path().join("index");
    for args in [
        &["search", "--stdin", "query"][..],
        &["--stdin", "search", "query"],
        &["--stdin", "status"],
    ] {
        assert_eq!(cli(&index).args(args).output()?.status.code(), Some(2));
    }
    let mut child = cli(&index)
        .args(["--stdin", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .context("missing stdin pipe")?
        .write_all(b"first\ninvalid\0query\nlast\n")?;
    let output = child.wait_with_output()?;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, b"[]\n");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("stdin line 2") && stderr.contains("NUL"),
        "{stderr}"
    );
    Ok(())
}

#[test]
fn terminal_messages_follow_locale_without_changing_json() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let index = temp.path().join("index");
    for (locale, usage, description, files) in [
        (
            "de_DE.UTF-8",
            "Aufruf:",
            "Lokale semantische Suche",
            "Dateien:",
        ),
        (
            "ru_RU.UTF-8",
            "Использование:",
            "Локальный семантический поиск",
            "Файлы:",
        ),
        ("pt_BR.UTF-8", "Uso:", "Busca semântica local", "Arquivos:"),
        (
            "fr_CA.UTF-8",
            "Utilisation:",
            "Recherche sémantique locale",
            "Fichiers:",
        ),
        (
            "es_MX.UTF-8",
            "Uso:",
            "Búsqueda semántica local",
            "Archivos:",
        ),
        (
            "it_IT.UTF-8",
            "Utilizzo:",
            "Ricerca semantica locale",
            "File:",
        ),
        ("zh_CN.UTF-8", "用法:", "本地语义搜索", "文件:"),
        (
            "ja_JP.UTF-8",
            "使用法:",
            "ローカルセマンティック検索",
            "ファイル:",
        ),
        (
            "nl_NL.UTF-8",
            "Gebruik:",
            "Lokale semantische zoekfunctie",
            "Bestanden:",
        ),
        (
            "pl_PL.UTF-8",
            "Użycie:",
            "Lokalne wyszukiwanie semantyczne",
            "Pliki:",
        ),
        (
            "tr_TR.UTF-8",
            "Kullanım:",
            "yerel anlamsal arama",
            "Dosyalar:",
        ),
    ] {
        let command = || {
            let mut command = cli(&index);
            command.env("LC_ALL", locale).env_remove("LANGUAGE");
            command
        };
        let help = String::from_utf8(success(command().arg("--help").output()?)?)?;
        assert!(help.contains(usage) && help.contains(description), "{help}");
        let status = command().arg("status").output()?;
        if cfg!(target_os = "linux") {
            let hint = String::from_utf8_lossy(&status.stderr);
            assert!(
                hint.contains("`semfind init`") && !has_init_hint(&status),
                "{hint}"
            );
        }
        let text = String::from_utf8(success(status)?)?;
        assert!(text.starts_with(files), "{text}");
        let status = success(command().args(["status", "--json"]).output()?)?;
        let status: serde_json::Value = serde_json::from_slice(&status)?;
        assert_eq!(status["files"], 0);
    }
    Ok(())
}

#[test]
#[ignore = "requires a local model and Python environment"]
fn real_model_searches_all_added_catalog_languages() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let index = temp.path().join("index");
    success(cli(&index).arg("index").output()?)?;
    for (install, brighter) in [
        (
            "Как установить новый пакет из репозитория?",
            "Как увеличить яркость экрана?",
        ),
        (
            "Como instalo um novo pacote?",
            "Como posso aumentar o brilho da tela?",
        ),
        (
            "Comment installer un nouveau paquet ?",
            "Comment augmenter la luminosité de mon écran ?",
        ),
        (
            "¿Cómo instalo un paquete nuevo?",
            "¿Cómo subo el brillo de la pantalla?",
        ),
        (
            "Come installo un nuovo pacchetto?",
            "Come aumento la luminosità dello schermo?",
        ),
        ("如何安装一个新的软件包？", "怎样把屏幕调亮？"),
        (
            "新しいパッケージをインストールするには？",
            "画面をもっと明るくするには？",
        ),
        (
            "Hoe installeer ik een nieuw pakket?",
            "Hoe maak ik mijn scherm helderder?",
        ),
        (
            "Jak zainstalować nowy pakiet?",
            "Jak zwiększyć jasność ekranu?",
        ),
        (
            "Yeni bir yazılım paketi nasıl kurulur?",
            "Ekran parlaklığını nasıl artırırım?",
        ),
    ] {
        for (query, category, expected) in [
            (install, "command", "command.packages.install.debian"),
            (brighter, "setting", "display.brightness"),
        ] {
            let output = success(
                cli(&index)
                    .args([
                        query,
                        "--category",
                        category,
                        "--distro",
                        "debian",
                        "--limit",
                        "1",
                        "--json",
                    ])
                    .output()?,
            )?;
            let hits: Vec<Hit> = serde_json::from_slice(&output)?;
            assert_eq!(
                hits.first().map(|hit| hit.id.as_str()),
                Some(expected),
                "{query}: {hits:?}"
            );
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires a local model and Python environment"]
fn real_model_finds_commands_from_questions_and_filters_distributions() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let index = temp.path().join("index");
    success(cli(&index).arg("index").output()?)?;
    let search = |query: &str, family: &str| -> Result<Vec<Hit>> {
        let output = success(
            cli(&index)
                .args([query, "--category", "command", "--distro", family, "--json"])
                .output()?,
        )?;
        Ok(serde_json::from_slice(&output)?)
    };
    for (family, distro, example) in [
        ("debian", Distro::Debian, "sudo apt install ripgrep"),
        ("arch", Distro::Arch, "sudo pacman -S ripgrep"),
    ] {
        let results = search("Wie installiere ich ein neues Paket?", family)?;
        let best = results.first().context("no command matched the question")?;
        assert_eq!(best.example.as_deref(), Some(example), "{results:?}");
        assert_eq!(best.category, Category::Command);
        assert_eq!(best.distro, Some(distro));
        assert!(
            results
                .iter()
                .all(|hit| hit.distro == Some(distro) || hit.distro == Some(Distro::Generic))
        );
    }
    for (family, expected) in [("debian", "apt search"), ("arch", "pacman -Ss")] {
        let results = search("Wie suche ich ein Paket in den Paketquellen?", family)?;
        assert_eq!(
            results.first().map(|hit| hit.title.as_str()),
            Some(expected),
            "{results:?}"
        );
    }
    let hits = search("Welche Ordner belegen am meisten Speicherplatz?", "generic")?;
    assert_eq!(
        hits.first().map(|hit| hit.title.as_str()),
        Some("du"),
        "{hits:?}"
    );
    assert!(hits.iter().all(|hit| hit.distro == Some(Distro::Generic)));
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a local model, Python environment and gzip"]
fn real_model_indexes_manuals_and_executable_names_and_refreshes_them() -> Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let temp = tempfile::tempdir()?;
    let index = temp.path().join("index");
    let manuals = temp.path().join("man");
    let section = manuals.join("man1");
    let bin = temp.path().join("bin");
    fs::create_dir_all(&section)?;
    fs::create_dir(&bin)?;
    let plain = section.join("samplehash.1");
    fs::write(
        &plain,
        ".TH SAMPLEHASH 1\n.SH NAME\nsamplehash \\- compute SHA-256 checksums\n.SH SYNOPSIS\n.B samplehash\n[\\fIFILE\\fR]...\n.SH DESCRIPTION\nPrint a checksum for a file and verify its integrity.\n",
    )?;
    fs::write(
        section.join("samplehash.1.gz"),
        success(Command::new("gzip").arg("-c").arg(&plain).output()?)?,
    )?;
    fs::remove_file(plain)?;
    fs::write(section.join("hashshortcut.1"), ".so man1/samplehash.1\n")?;
    symlink("samplehash.1.gz", section.join("hashalias.1.gz"))?;
    let executable = bin.join("undocumented-tool");
    fs::write(&executable, "#!/bin/sh\nexit 0\n")?;
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755))?;
    let system_path = env::var_os("PATH").unwrap_or_default();
    let path = env::join_paths(std::iter::once(bin).chain(env::split_paths(&system_path)))?;
    let run = |args: &[&str]| -> Result<Vec<u8>> {
        success(
            cli(&index)
                .env("MANPATH", &manuals)
                .env("PATH", &path)
                .args(args)
                .output()?,
        )
    };
    let search = |query: &str| -> Result<Vec<Hit>> {
        Ok(serde_json::from_slice(&run(&[
            query,
            "--category",
            "command",
            "--json",
        ])?)?)
    };
    run(&["index", "--manpages"])?;
    for name in ["samplehash", "hashshortcut", "hashalias"] {
        let results = search(name)?;
        let hit = results.first().context("manual should be found by name")?;
        assert!(
            hit.exact && hit.snippet.contains("compute SHA-256 checksums"),
            "{hit:?}"
        );
        assert!(hit.snippet.contains("samplehash [FILE]"), "{hit:?}");
        assert_eq!(
            hit.example.as_deref(),
            Some(format!("man -- 1 {name}").as_str())
        );
    }
    let result = search("Wie prüfe ich Dateien mit samplehash?")?;
    let named = result
        .first()
        .context("command explicitly mentioned in query")?;
    assert_eq!(named.title, "samplehash");
    let other = if named.distro == Some(Distro::Arch) {
        "debian"
    } else {
        "arch"
    };
    let foreign: Vec<Hit> = serde_json::from_slice(&run(&[
        "samplehash",
        "--category",
        "command",
        "--distro",
        other,
        "--json",
    ])?)?;
    assert!(
        foreign
            .iter()
            .all(|hit| !hit.id.starts_with("command.local."))
    );
    let results = search("undocumented-tool")?;
    let hit = results
        .first()
        .context("executable should be found by name")?;
    assert!(hit.exact && hit.example.is_none(), "{hit:?}");
    run(&["index"])?;
    assert!(search("samplehash")?[0].exact);

    fs::remove_file(section.join("samplehash.1.gz"))?;
    fs::remove_file(section.join("hashshortcut.1"))?;
    fs::remove_file(section.join("hashalias.1.gz"))?;
    fs::remove_file(executable)?;
    run(&["index", "--manpages"])?;
    for removed in [
        "samplehash",
        "hashshortcut",
        "hashalias",
        "undocumented-tool",
    ] {
        assert!(search(removed)?.iter().all(|hit| hit.title != removed));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a local model and Python environment"]
fn real_model_init_indexes_home_desktop_applications_and_manuals() -> Result<()> {
    let temp = tempfile::Builder::new().prefix("semfind-init-").tempdir()?;
    let index = temp.path().join("index");
    let home = temp.path().join("home");
    let user_apps = home.join(".local/share/applications");
    let system_data = temp.path().join("system-share");
    let system_apps = system_data.join("applications");
    let manual_root = temp.path().join("man");
    let manual = manual_root.join("man1").join("init-example.1");
    let caption_model_dir = temp.path().join("incomplete-caption-model");
    fs::create_dir_all(&user_apps)?;
    fs::create_dir_all(&system_apps)?;
    fs::create_dir_all(manual_root.join("man1"))?;
    fs::create_dir(&caption_model_dir)?;
    fs::write(
        &manual,
        ".TH INIT-EXAMPLE 1\n.SH NAME\ninit-example \\- examine a sparse file\n.SH SYNOPSIS\n.B init-example\nFILE\n",
    )?;
    fs::create_dir(home.join("Private"))?;
    fs::write(home.join("notes.txt"), "Document available for search")?;
    fs::write(home.join("Private/secret.txt"), "Excluded document")?;
    fs::write(
        system_apps.join("viewer.desktop"),
        "[Desktop Entry]\nType=Application\nName=System Viewer\n",
    )?;
    fs::write(
        user_apps.join("viewer.desktop"),
        "[Desktop Entry]\nType=Application\nName=My Viewer\nGenericName[de]=Bildbetrachter\nGenericName[es_MX]=Visor de imágenes\nKeywords=screenshot;photo;\nOnlyShowIn=COSMIC;\n",
    )?;
    fs::write(
        system_apps.join("hidden.desktop"),
        "[Desktop Entry]\nType=Application\nName=Hidden Viewer\n",
    )?;
    fs::write(
        user_apps.join("hidden.desktop"),
        "[Desktop Entry]\nHidden=true\n",
    )?;
    fs::write(
        system_apps.join("other.desktop"),
        "[Desktop Entry]\nType=Application\nName=Other Viewer\nNotShowIn=COSMIC;\n",
    )?;
    let bluetooth = system_apps.join("com.system76.CosmicSettings.Bluetooth.desktop");
    fs::write(
        &bluetooth,
        "[Desktop Entry]\nType=Application\nName=Bluetooth\nKeywords[de]=Funkgeräte;\nExec=cosmic-settings bluetooth\nOnlyShowIn=COSMIC;\nNoDisplay=true\n",
    )?;
    let command = || {
        let mut command = cli(&index);
        command
            .env_remove("XDG_DATA_HOME")
            .env("HOME", &home)
            .env("XDG_DATA_DIRS", &system_data)
            .env("XDG_CURRENT_DESKTOP", "COSMIC")
            .env("SEMFIND_CAPTION_MODEL_DIR", &caption_model_dir)
            .env("MANPATH", &manual_root);
        command
    };
    let run = |args: &[&str]| -> Result<Vec<u8>> { success(command().args(args).output()?) };
    let invalid_manual_root = temp.path().join("not-a-manual-directory");
    fs::write(&invalid_manual_root, "")?;
    let failed_init = command()
        .env("MANPATH", &invalid_manual_root)
        .arg("init")
        .output()?;
    assert_eq!(failed_init.status.code(), Some(1));
    let after_failure = command().args(["status", "--json"]).output()?;
    assert!(has_init_hint(&after_failure));
    let status: serde_json::Value = serde_json::from_slice(&success(after_failure)?)?;
    assert_eq!(status["files"], 0, "{status}");

    let first_init = command().args(["init", "--exclude", "Private"]).output()?;
    assert!(String::from_utf8_lossy(&first_init.stderr).contains("Florence-2 unavailable"));
    success(first_init)?;
    let status_output = command().args(["status", "--json"]).output()?;
    assert!(!has_init_hint(&status_output));
    let status: serde_json::Value = serde_json::from_slice(&success(status_output)?)?;
    assert_eq!(status["roots"], serde_json::json!([home]));
    assert_eq!(status["files"], 1, "{status}");
    assert_eq!(status["applications"], 1, "{status}");
    assert_eq!(status["settings"], 8, "{status}");
    let bluetooth_hits: Vec<Hit> = serde_json::from_slice(&run(&[
        "Funkgeräte",
        "--category",
        "setting",
        "--limit",
        "1",
        "--json",
    ])?)?;
    assert_eq!(
        bluetooth_hits[0].id,
        "setting.local.cosmic.com.system76.CosmicSettings.Bluetooth.desktop"
    );
    assert_eq!(bluetooth_hits[0].desktop.as_deref(), Some("cosmic"));
    let refresh = String::from_utf8(run(&["index"])?)?;
    assert!(refresh.contains("Written: 0"), "{refresh}");
    fs::remove_file(bluetooth)?;
    let refresh = String::from_utf8(run(&["index"])?)?;
    assert!(refresh.contains("Removed: 1"), "{refresh}");
    let status: serde_json::Value = serde_json::from_slice(&run(&["status", "--json"])?)?;
    assert_eq!(status["settings"], 7, "{status}");
    let commands = status["commands"].as_u64().context("command count")?;
    assert!(commands > 0);
    let hits: Vec<Hit> = serde_json::from_slice(&run(&[
        "Bildbetrachter",
        "--category",
        "application",
        "--json",
    ])?)?;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].category, Category::Application);
    assert_eq!(hits[0].id, "viewer.desktop");
    assert_eq!(hits[0].title, "My Viewer");
    let spanish: Vec<Hit> = serde_json::from_slice(&run(&[
        "Visor de imágenes",
        "--category",
        "application",
        "--json",
    ])?)?;
    assert_eq!(
        spanish.first().map(|hit| hit.id.as_str()),
        Some("viewer.desktop")
    );
    let manuals: Vec<Hit> = serde_json::from_slice(&run(&[
        "init-example",
        "--category",
        "command",
        "--limit",
        "1",
        "--json",
    ])?)?;
    let hit = manuals.first().context("init indexed the local manual")?;
    assert_eq!(hit.id, "command.local.man.1.init-example");
    assert!(hit.snippet.contains("examine a sparse file"), "{hit:?}");
    assert_eq!(hit.example.as_deref(), Some("man -- 1 init-example"));

    fs::remove_file(user_apps.join("viewer.desktop"))?;
    fs::remove_file(system_apps.join("viewer.desktop"))?;
    fs::remove_file(manual)?;
    let next_init = command()
        .args(["init", "--no-caption-images", "--no-gpu-hint"])
        .output()?;
    assert!(!String::from_utf8_lossy(&next_init.stderr).contains("Florence-2"));
    assert!(!String::from_utf8_lossy(&next_init.stderr).contains("Total indexing time"));
    assert!(!String::from_utf8_lossy(&next_init.stderr).contains("GPU setup instructions"));
    let report = String::from_utf8(success(next_init)?)?;
    assert!(
        report.contains(&format!(
            "Written: 0 | Unchanged: {} | Removed: 2",
            7 + commands
        )),
        "{report}"
    );
    let status: serde_json::Value = serde_json::from_slice(&run(&["status", "--json"])?)?;
    assert_eq!(status["files"], 1, "{status}");
    assert_eq!(status["applications"], 0, "{status}");
    assert_eq!(status["commands"], commands - 1, "{status}");

    let extra = temp.path().join("extra");
    fs::create_dir_all(extra.join("Private"))?;
    fs::write(extra.join("extra.txt"), "Another indexed document")?;
    fs::write(
        extra.join("Private/secret.txt"),
        "Another excluded document",
    )?;
    run(&["index", extra.to_str().unwrap(), "--exclude", "Private"])?;
    let before: serde_json::Value = serde_json::from_slice(&run(&["status", "--json"])?)?;
    let timed = command()
        .args([
            "--device",
            "cpu",
            "init",
            "--force",
            "--time",
            "--no-caption-images",
        ])
        .output()?;
    let stderr = String::from_utf8_lossy(&timed.stderr);
    assert!(stderr.contains("semfind: ONNX Runtime (startup): CPUExecutionProvider"));
    assert_eq!(stderr.matches("A GPU can compute embeddings").count(), 1);
    assert!(stderr.contains("semfind#run-inference-on-an-nvidia-gpu"));
    assert!(stderr.contains("semfind#amd-gpus"));
    for label in [
        "semfind: Total indexing time",
        "  Preparing models",
        "  Indexing catalogs",
        "  Checking files",
        "  Indexing applications",
        "  Indexing local commands",
        "  Saving the index",
    ] {
        let seconds: f64 = stderr
            .lines()
            .find_map(|line| line.strip_prefix(label)?.strip_suffix(" s"))
            .with_context(|| format!("missing timing for {label} in {stderr}"))?
            .trim()
            .parse()?;
        assert!(seconds.is_finite() && seconds >= 0.0);
    }
    let rebuilt = String::from_utf8(success(timed)?)?;
    assert!(!rebuilt.contains("Total indexing time"));
    assert!(!rebuilt.contains("GPU setup"));
    assert!(
        rebuilt.contains(&format!("Written: {} | Unchanged: 0", 8 + commands)),
        "{rebuilt}"
    );
    let after: serde_json::Value = serde_json::from_slice(&run(&["status", "--json"])?)?;
    assert_eq!(after, before);
    assert_eq!(after["files"], 2, "{after}");

    fs::write(home.join("notes.txt"), "New content that should roll back")?;
    let failed_rebuild = command()
        .env("MANPATH", &invalid_manual_root)
        .args(["init", "--force", "--no-caption-images"])
        .output()?;
    assert_eq!(failed_rebuild.status.code(), Some(1));
    let query = ["--device", "cpu", "notes.txt", "--limit", "1", "--json"];
    let search = command().args(query).output()?;
    let hint = String::from_utf8_lossy(&search.stderr);
    assert_eq!(hint.matches("GPU setup instructions").count(), 1);
    #[cfg(target_os = "linux")]
    for backend in ["cuda", "migraphx"] {
        assert_eq!(
            hint.matches(&format!("semfind setup-gpu {backend}"))
                .count(),
            1
        );
    }
    let search_output = success(search)?;
    let quiet = command().args(query).arg("--no-gpu-hint").output()?;
    assert!(!String::from_utf8_lossy(&quiet.stderr).contains("GPU setup instructions"));
    assert!(!String::from_utf8_lossy(&quiet.stderr).contains("semfind setup-gpu"));
    assert_eq!(success(quiet)?, search_output);
    let quiet_env = command()
        .env("SEMFIND_NO_GPU_HINT", "true")
        .args(query)
        .output()?;
    assert!(!String::from_utf8_lossy(&quiet_env.stderr).contains("GPU setup instructions"));
    assert!(!String::from_utf8_lossy(&quiet_env.stderr).contains("semfind setup-gpu"));
    assert_eq!(success(quiet_env)?, search_output);
    let hits: Vec<Hit> = serde_json::from_slice(&search_output)?;
    assert_eq!(hits[0].snippet, "Document available for search");
    let after_failure: serde_json::Value = serde_json::from_slice(&run(&["status", "--json"])?)?;
    assert_eq!(after_failure, before);
    Ok(())
}

#[test]
#[ignore = "requires a local model and Python environment"]
fn real_model_routes_explicit_application_requests() -> Result<()> {
    let temp = tempfile::Builder::new()
        .prefix("semfind-chat-app-")
        .tempdir()?;
    let index = temp.path().join("index");
    let home = temp.path().join("home");
    let empty = temp.path().join("empty");
    let data = temp.path().join("data");
    let apps = data.join("applications");
    fs::create_dir(&home)?;
    fs::create_dir(&empty)?;
    fs::create_dir_all(&apps)?;
    let messenger = apps.join("voices.desktop");
    fs::write(
        &messenger,
        "[Desktop Entry]\nType=Application\nName=Voices\nComment=Voice and text chat\nGenericName=Internet Messenger\n",
    )?;
    fs::write(
        apps.join("store.desktop"),
        "[Desktop Entry]\nType=Application\nName=App Store\nComment=Programme installieren und aktualisieren\n",
    )?;
    let filename = "Ein Programm zum Chatten.md";
    fs::write(home.join(filename), "A document about chat applications.")?;
    let command = || {
        let mut command = cli(&index);
        command
            .env("HOME", &home)
            .env("XDG_DATA_HOME", &data)
            .env("XDG_DATA_DIRS", &empty)
            .env("MANPATH", &empty)
            .env("PATH", &empty);
        command
    };
    let run = |args: &[&str]| -> Result<Vec<u8>> { success(command().args(args).output()?) };
    run(&["init", "--no-caption-images"])?;
    for (query, expected) in [
        (
            "Ein Programm zum Installieren von Programmen",
            "store.desktop",
        ),
        ("An app for voice and text chat?", "voices.desktop"),
    ] {
        let hits: Vec<Hit> = serde_json::from_slice(&run(&[query, "--json"])?)?;
        assert_eq!(
            hits.first().map(|hit| hit.id.as_str()),
            Some(expected),
            "{hits:?}"
        );
        assert!(hits.iter().all(|hit| hit.category == Category::Application));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let cuda = data.join("semfind/runtime/cuda/bin/python");
        fs::create_dir_all(cuda.parent().unwrap())?;
        fs::write(
            &cuda,
            "#!/bin/sh\n[ \"$6\" = cuda-auto ] || exit 64\nprintf '%s\\n' '{\"error\":\"test CUDA unavailable\"}'\n",
        )?;
        fs::set_permissions(&cuda, fs::Permissions::from_mode(0o700))?;
        let auto = command()
            .env("SEMFIND_DEVICE", "auto")
            .args([
                "An app for voice and text chat?",
                "--json",
                "--time",
                "--no-daemon",
                "--no-cache",
            ])
            .output()?;
        let stderr = String::from_utf8_lossy(&auto.stderr);
        assert!(stderr.contains("test CUDA unavailable"), "{stderr}");
        assert!(stderr.contains("ONNX Runtime (startup): CPUExecutionProvider"));
        let hits: Vec<Hit> = serde_json::from_slice(&success(auto)?)?;
        assert_eq!(hits[0].id, "voices.desktop");

        let python = env::var_os("SEMFIND_PYTHON").context("set SEMFIND_PYTHON")?;
        let explicit = command()
            .env("SEMFIND_DEVICE", "auto")
            .args([
                "search",
                "An app for voice and text chat?",
                "--json",
                "--python",
            ])
            .arg(python)
            .output()?;
        assert!(!String::from_utf8_lossy(&explicit.stderr).contains("test CUDA unavailable"));
        let hits: Vec<Hit> = serde_json::from_slice(&success(explicit)?)?;
        assert_eq!(hits[0].id, "voices.desktop");
    }
    let exact: Vec<Hit> = serde_json::from_slice(&run(&[filename, "--json"])?)?;
    assert_eq!(exact[0].title, filename);
    assert!(exact[0].exact);
    let filtered: Vec<Hit> = serde_json::from_slice(&run(&[
        "Ein Programm zum Chatten",
        "--category",
        "file",
        "--json",
    ])?)?;
    assert_eq!(filtered[0].category, Category::File);

    fs::remove_file(messenger)?;
    run(&["init", "--no-caption-images"])?;
    let hits: Vec<Hit> =
        serde_json::from_slice(&run(&["An app for voice and text chat?", "--json"])?)?;
    assert!(
        hits.iter().all(|hit| hit.id != "voices.desktop"),
        "{hits:?}"
    );
    Ok(())
}

#[test]
#[ignore = "requires a local model, Python environment and pdftotext"]
fn real_model_searches_across_languages_and_indexes_pdf() -> Result<()> {
    ensure!(
        env::var_os("SEMFIND_MODEL_DIR").is_some(),
        "set SEMFIND_MODEL_DIR"
    );
    let temp = tempfile::Builder::new().prefix("semfind-test-").tempdir()?;
    let index = temp.path().join("index");
    let root = temp.path().join("documents");
    fs::create_dir(&root)?;
    fs::write(
        root.join("a.txt"),
        "The hospital must protect patient records. Encrypt personal data and restrict access to authorised staff.",
    )?;
    fs::write(
        root.join("b.txt"),
        "Mix flour, yeast and water, then bake the dough in a hot oven to make bread.",
    )?;
    fs::write(
        root.join("data-retention.md"),
        include_str!("../../../examples/documents/data-retention.md"),
    )?;
    fs::write(
        root.join("c.pdf"),
        pdf(&[
            "Workshop report introduction.",
            "",
            "Workshop report: ERROR E-0042. The pump outlet was blocked.",
        ]),
    )?;
    fs::write(root.join("workshop.png"), b"metadata-only image fixture")?;
    fs::write(root.join("workshop.jpg"), b"metadata-only image fixture")?;
    fs::write(root.join("workshop.mp4"), b"metadata-only video fixture")?;
    fs::write(root.join("workshop.flac"), b"metadata-only audio fixture")?;
    success(cli(&index).arg("index").arg(&root).output()?)?;
    let search = |args: &[&str]| -> Result<Vec<Hit>> {
        let result = success(cli(&index).args(args).arg("--json").output()?)?;
        Ok(serde_json::from_slice(&result)?)
    };
    let german = search(&[
        "Wie schütze ich vertrauliche Krankenakten?",
        "--type",
        "txt",
        "--limit",
        "1",
    ])?;
    assert_eq!(german[0].title, "a.txt");
    assert_eq!(
        german[0].location,
        Some(HitLocation::Lines {
            line_start: 1,
            line_end: 1,
        })
    );
    let english = search(&[
        "How do I make a loaf at home?",
        "--type",
        "txt",
        "--limit",
        "1",
    ])?;
    assert_eq!(english[0].title, "b.txt");
    let pdf = search(&["E-0042", "--type", "pdf", "--limit", "1"])?;
    assert_eq!(pdf[0].title, "c.pdf");
    assert!(pdf[0].exact && pdf[0].snippet.contains("pump outlet"));
    assert!(!pdf[0].snippet.contains("introduction"));
    assert_eq!(pdf[0].location, Some(HitLocation::Page { page: 3 }));
    let terminal = success(cli(&index).args(["E-0042", "--type", "pdf"]).output()?)?;
    assert!(String::from_utf8(terminal)?.contains("c.pdf#page=3"));
    let missing_python = temp.path().join("missing-python");
    let media_search = |args: &[&str]| -> Result<Vec<Hit>> {
        let result = success(
            cli(&index)
                .arg("--python")
                .arg(&missing_python)
                .args(args)
                .arg("--json")
                .output()?,
        )?;
        Ok(serde_json::from_slice(&result)?)
    };
    let images = media_search(&["--kind", "image"])?;
    assert_eq!(
        images
            .iter()
            .map(|hit| hit.title.as_str())
            .collect::<Vec<_>>(),
        ["workshop.jpg", "workshop.png"]
    );
    let videos = media_search(&["workshop", "--kind", "video"])?;
    assert_eq!(videos.len(), 1);
    assert_eq!(videos[0].title, "workshop.mp4");
    assert!(videos[0].location.is_none());
    let audio = media_search(&["search", "--kind", "audio"])?;
    assert_eq!(audio.len(), 1);
    assert_eq!(audio[0].title, "workshop.flac");
    let named_audio = media_search(&["search", "--kind", "audio", "workshop"])?;
    assert_eq!(named_audio.len(), 1);
    assert_eq!(named_audio[0].path, audio[0].path);
    assert_eq!(
        media_search(&["workshop", "--type", "mp4"])?[0].title,
        "workshop.mp4"
    );
    let settings = search(&[
        "Mein Bildschirm ist zu dunkel",
        "--category",
        "settings",
        "--limit",
        "1",
    ])?;
    assert_eq!(settings[0].id, "display.brightness");
    assert!(settings[0].location.is_none());
    for (query, id) in [
        ("Sprache ändern", "system.language"),
        ("auflösung", "display.mode"),
        ("hertz", "display.mode"),
    ] {
        let hits = search(&[query, "--category", "settings", "--limit", "1"])?;
        assert_eq!(hits.first().map(|hit| hit.id.as_str()), Some(id), "{query}");
    }
    let retention = search(&[
        "Wie lange sollen personenbezogene Daten gespeichert werden?",
        "--type",
        "md",
    ])?;
    assert_eq!(retention[0].title, "data-retention.md");
    for unrelated in [
        "neutrino spectroscopy orbital decay",
        "Schwarze Löcher in der Milchstraße",
    ] {
        assert!(
            search(&[unrelated, "--type", "md"])?.is_empty(),
            "{unrelated}"
        );
    }
    Ok(())
}

fn pdf(pages: &[&str]) -> Vec<u8> {
    let children = (0..pages.len())
        .map(|index| format!("{} 0 R", 4 + index * 2))
        .collect::<Vec<_>>()
        .join(" ");
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        format!(
            "<< /Type /Pages /Kids [{children}] /Count {} >>",
            pages.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
    ];
    for text in pages {
        let contents = objects.len() + 2;
        let stream = format!("BT /F1 14 Tf 25 100 Td ({text}) Tj ET\n");
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 200] /Resources << /Font << /F1 3 0 R >> >> /Contents {contents} 0 R >>"
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{stream}endstream",
            stream.len()
        ));
    }
    let mut doc = String::from("%PDF-1.4\n");
    let mut offsets = String::from("0000000000 65535 f \n");
    for (i, object) in objects.iter().enumerate() {
        offsets.push_str(&format!("{:010} 00000 n \n", doc.len()));
        doc.push_str(&format!("{} 0 obj\n{object}\nendobj\n", i + 1));
    }
    let start = doc.len();
    let size = objects.len() + 1;
    doc.push_str(&format!(
        "xref\n0 {size}\n{offsets}trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n"
    ));
    doc.into_bytes()
}
