use std::path::Path;

#[test]
fn test_dockerignore_excludes_critical_artifacts_and_secrets() {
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
