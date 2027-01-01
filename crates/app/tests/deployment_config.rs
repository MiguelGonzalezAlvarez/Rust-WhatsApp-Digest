use std::path::Path;

#[test]
fn test_docker_ignore_exclusions() {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let root_dir = Path::new(manifest_dir)
        .parent()
        .and_then(|p| p.parent())
        .expect("repository root dir");
    let dockerignore_path = root_dir.join(".dockerignore");

    assert!(
        dockerignore_path.exists(),
        ".dockerignore must exist at repository root"
    );

    let content = std::fs::read_to_string(&dockerignore_path).expect("read .dockerignore");
    let lines: Vec<&str> = content
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();

    assert!(
        lines.contains(&"target/"),
        ".dockerignore must exclude target/"
    );
    assert!(lines.contains(&".git/"), ".dockerignore must exclude .git/");
    assert!(lines.contains(&"data/"), ".dockerignore must exclude data/");
    assert!(
        lines.contains(&".env") || lines.contains(&".env*"),
        ".dockerignore must exclude .env"
    );
    assert!(
        lines.iter().any(|l| l.contains("*.db")),
        ".dockerignore must exclude database files (*.db*)"
    );
}

#[test]
fn test_dockerfile_hardens_non_root_and_healthcheck() {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let root_dir = Path::new(manifest_dir)
        .parent()
        .and_then(|p| p.parent())
        .expect("repository root dir");
    let dockerfile_path = root_dir.join("Dockerfile");

    assert!(
        dockerfile_path.exists(),
        "Dockerfile must exist at repository root"
    );

    let content = std::fs::read_to_string(&dockerfile_path).expect("read Dockerfile");

    assert!(
        content.contains("useradd") && content.contains("appuser"),
        "Dockerfile must create a dedicated non-root user (appuser)"
    );
    assert!(
        content.contains("USER appuser"),
        "Dockerfile must execute as non-root user appuser"
    );
    assert!(
        content.contains("HEALTHCHECK") && content.contains("/healthz"),
        "Dockerfile must define a HEALTHCHECK verifying the /healthz endpoint"
    );
    assert!(
        content.contains("curl"),
        "Dockerfile runtime stage must install curl for container health checks"
    );
}

#[test]
fn test_docker_compose_wires_optional_env_file() {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let root_dir = Path::new(manifest_dir)
        .parent()
        .and_then(|p| p.parent())
        .expect("repository root dir");
    let compose_path = root_dir.join("docker-compose.yml");

    assert!(
        compose_path.exists(),
        "docker-compose.yml must exist at repository root"
    );

    let content = std::fs::read_to_string(&compose_path).expect("read docker-compose.yml");

    assert!(
        content.contains("env_file:"),
        "docker-compose.yml must include env_file configuration"
    );
    assert!(
        content.contains(".env"),
        "docker-compose.yml must reference .env file"
    );
    assert!(
        content.contains("required: false"),
        "docker-compose.yml env_file must set required: false for optional loading"
    );
}

#[test]
fn test_systemd_service_hardening_and_no_tray() {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let root_dir = Path::new(manifest_dir)
        .parent()
        .and_then(|p| p.parent())
        .expect("repository root dir");
    let service_path = root_dir.join("contrib").join("whatsapp-digest.service");

    assert!(
        service_path.exists(),
        "contrib/whatsapp-digest.service must exist"
    );

    let content =
        std::fs::read_to_string(&service_path).expect("read contrib/whatsapp-digest.service");

    assert!(
        content.contains("--no-tray"),
        "systemd ExecStart must pass --no-tray flag"
    );
    assert!(
        content.contains("EnvironmentFile="),
        "systemd service must specify optional EnvironmentFile"
    );
    assert!(
        content.contains("NoNewPrivileges=yes"),
        "systemd service must enable NoNewPrivileges=yes"
    );
    assert!(
        content.contains("PrivateTmp=yes"),
        "systemd service must enable PrivateTmp=yes"
    );
}

#[test]
fn test_ci_workflow_cross_platform_and_permissions() {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let root_dir = Path::new(manifest_dir)
        .parent()
        .and_then(|p| p.parent())
        .expect("repository root dir");
    let ci_path = root_dir.join(".github").join("workflows").join("ci.yml");

    assert!(ci_path.exists(), ".github/workflows/ci.yml must exist");

    let content = std::fs::read_to_string(&ci_path).expect("read ci.yml");

    assert!(
        content.contains("permissions:") && content.contains("contents: read"),
        "CI workflow must enforce least-privilege permissions: contents: read"
    );
    assert!(
        content.contains("macos-latest") && content.contains("windows-latest"),
        "CI workflow must test on macos-latest and windows-latest matrix"
    );
    assert!(
        content.contains("cargo check --workspace"),
        "Cross-platform CI job must run cargo check --workspace"
    );
}

#[test]
fn test_factory_scripts_secret_regex_and_preflight_filtering() {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let root_dir = Path::new(manifest_dir)
        .parent()
        .and_then(|p| p.parent())
        .expect("repository root dir");

    let check_path = root_dir
        .join(".factory")
        .join("scripts")
        .join("factory-check.sh");
    assert!(check_path.exists(), "factory-check.sh must exist");
    let check_content = std::fs::read_to_string(&check_path).expect("read factory-check.sh");

    assert!(
        check_content.contains("ghp_"),
        "factory-check.sh SECRET_REGEX must match GitHub classic PATs (ghp_)"
    );
    assert!(
        check_content.contains("github_pat_"),
        "factory-check.sh SECRET_REGEX must match fine-grained GitHub PATs (github_pat_)"
    );
    assert!(
        check_content.contains("xsmtpsib-"),
        "factory-check.sh SECRET_REGEX must match Brevo SMTP keys (xsmtpsib-)"
    );
    // Verified using separate substrings to avoid self-triggering git grep in Gate 0/4
    assert!(
        check_content.contains("BEGIN") && check_content.contains("PRIVATE KEY"),
        "factory-check.sh SECRET_REGEX must match private key headers"
    );

    let preflight_path = root_dir
        .join(".factory")
        .join("scripts")
        .join("factory-preflight.sh");
    assert!(preflight_path.exists(), "factory-preflight.sh must exist");
    let preflight_content =
        std::fs::read_to_string(&preflight_path).expect("read factory-preflight.sh");

    assert!(
        preflight_content.contains("startswith(\"factory/\")"),
        "factory-preflight.sh must filter open PRs to factory/* branches"
    );
    assert!(
        preflight_content.contains("open_factory_pr_count"),
        "factory-preflight.sh must output open_factory_pr_count"
    );
}

#[test]
fn test_documentation_drift_fixes() {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let root_dir = Path::new(manifest_dir)
        .parent()
        .and_then(|p| p.parent())
        .expect("repository root dir");

    let loop_path = root_dir
        .join(".factory")
        .join("prompts")
        .join("autonomous-loop.md");
    let loop_content = std::fs::read_to_string(&loop_path).expect("read autonomous-loop.md");
    assert!(
        !loop_content.contains("/home/aroukig"),
        "autonomous-loop.md must not contain hardcoded personal home directory path"
    );

    let builder_path = root_dir.join(".factory").join("prompts").join("builder.md");
    let builder_content = std::fs::read_to_string(&builder_path).expect("read builder.md");
    assert!(
        builder_content.contains("factory/issue-<N>-<slug>"),
        "builder.md must document factory/issue-<N>-<slug> branch naming per POLICY.md"
    );
    assert!(
        !builder_content.contains("feat/..."),
        "builder.md must not reference outdated feat/... branch prefix"
    );

    let readme_path = root_dir.join("README.md");
    let readme_content = std::fs::read_to_string(&readme_path).expect("read README.md");
    assert!(
        readme_content.contains("--no-tray"),
        "README.md must document --no-tray flag"
    );
    assert!(
        readme_content.contains("--data-dir"),
        "README.md must document --data-dir option"
    );
    assert!(
        readme_content.contains("auto-launch"),
        "README.md must document desktop autostart capability"
    );
    assert!(
        readme_content.contains("contrib/whatsapp-digest.service"),
        "README.md must document systemd service unit"
    );
}

#[test]
fn test_release_workflow_structure_and_permissions() {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let root_dir = Path::new(manifest_dir)
        .parent()
        .and_then(|p| p.parent())
        .expect("repository root dir");
    let release_path = root_dir
        .join(".github")
        .join("workflows")
        .join("release.yml");

    assert!(
        release_path.exists(),
        ".github/workflows/release.yml must exist"
    );

    let content = std::fs::read_to_string(&release_path).expect("read release.yml");

    assert!(
        content.contains("tags:") && content.contains("- 'v*'"),
        "Release workflow must trigger on push tags v*"
    );
    assert!(
        content.contains("permissions:") && content.contains("contents: write"),
        "Release workflow must declare permissions: contents: write"
    );
    assert!(
        content.contains("x86_64-unknown-linux-gnu"),
        "Release workflow must target x86_64 Linux"
    );
    assert!(
        content.contains("aarch64-apple-darwin"),
        "Release workflow must target aarch64 Apple Silicon macOS"
    );
    assert!(
        content.contains("x86_64-apple-darwin"),
        "Release workflow must target x86_64 Intel macOS"
    );
    assert!(
        content.contains("x86_64-pc-windows-msvc"),
        "Release workflow must target x86_64 Windows"
    );
    assert!(
        content.contains(".tar.gz") && content.contains(".zip"),
        "Release workflow must package archives (.tar.gz for Unix and .zip for Windows)"
    );
    assert!(
        content.contains(".sha256"),
        "Release workflow must generate SHA256 checksums"
    );
    assert!(
        content.contains("action-gh-release"),
        "Release workflow must use action-gh-release to publish release assets"
    );
}

#[test]
fn test_readme_data_backup_and_prebuilt_binaries() {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let root_dir = Path::new(manifest_dir)
        .parent()
        .and_then(|p| p.parent())
        .expect("repository root dir");

    let readme_path = root_dir.join("README.md");
    let readme_content = std::fs::read_to_string(&readme_path).expect("read README.md");

    assert!(
        readme_content.contains("releases") || readme_content.contains("Releases"),
        "README.md must reference prebuilt binary releases"
    );
    assert!(
        readme_content.contains("x86_64-unknown-linux-gnu")
            && readme_content.contains("aarch64-apple-darwin")
            && readme_content.contains("x86_64-pc-windows-msvc"),
        "README.md must list prebuilt assets for Linux, macOS and Windows"
    );
    assert!(
        readme_content.contains("digest.db") && readme_content.contains("whatsapp_session.db"),
        "README.md must document digest.db and whatsapp_session.db"
    );
    assert!(
        readme_content.contains("Backup & Restore") || readme_content.contains("Respaldo"),
        "README.md must have a Backup & Restore section"
    );
    assert!(
        readme_content.contains("chmod 700") && readme_content.contains("chmod 600"),
        "README.md must document secure file permissions for backup restoration"
    );
}
