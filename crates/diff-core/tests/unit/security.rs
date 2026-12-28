//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

#[test]
fn parses_clean_and_threat_reports() {
    let clean = parse_report("Scan completed. Threats detected: 0");
    assert!(clean.threats.is_empty());

    let threats = parse_report("Detected: Mock.Threat C:\\samples\\bad.exe\nScan completed");
    assert_eq!(threats.threats.len(), 1);
    assert!(threats.threats[0].contains("bad.exe"));
}

#[test]
fn explicit_installation_is_used() {
    let path = std::env::current_exe().unwrap();
    let installation = detect_kaspersky(Some(&path)).unwrap();
    assert_eq!(installation.executable, path);
    assert!(installation.service_running.is_none());
}

#[test]
fn scans_with_mock_kaspersky_command() {
    let directory = tempfile::tempdir().unwrap();
    let sample = directory.path().join("sample.bin");
    std::fs::write(&sample, b"not malware").unwrap();

    #[cfg(windows)]
    let script = {
        let script = directory.path().join("mock-avp.cmd");
        let report = "Detected: Mock.Threat C:\\sample.bin";
        let mut content = String::new();
        content.push_str(&["@echo", "off"].join(" "));
        content.push_str("\r\n");
        content.push_str(&["set", "\"REPORT=%~2\""].join(" "));
        content.push_str("\r\n");
        content.push_str(&["set", "\"REPORT=%REPORT:/R:=%\""].join(" "));
        content.push_str("\r\n");
        content.push_str(&["echo", report, ">\"%REPORT%\""].join(" "));
        content.push_str("\r\n");
        content.push_str(&["exit", "/b", "0"].join(" "));
        content.push_str("\r\n");
        std::fs::write(&script, content).unwrap();
        script
    };
    #[cfg(not(windows))]
    let script = {
        let script = directory.path().join("mock-avp.sh");
        let report = "Detected: Mock.Threat /sample.bin";
        let mut content = String::from("#!/bin/sh\n");
        content.push_str("report=\"${2#/R:}\"\n");
        content.push_str(&format!("printf '%s\\n' '{report}' > \"$report\"\n"));
        std::fs::write(&script, content).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&script, permissions).unwrap();
        script
    };

    let outcome = scan_paths(
        Some(&script),
        &[sample.as_path()],
        Duration::from_secs(5),
        None,
    );
    match outcome {
        ScanOutcome::Threats(threats) => assert!(threats[0].contains("Mock.Threat")),
        other => panic!("unexpected scan outcome: {other:?}"),
    }
}
