pub fn render(report: &crate::model::DiffReport) -> String {
    serde_json::to_string_pretty(report).unwrap_or_else(|_| "{}".to_string())
}

pub fn render_summary(report: &crate::model::DiffReport) -> String {
    let changed_paths = crate::render::changed_entries(&report.root)
        .into_iter()
        .map(|(marker, path)| serde_json::json!({"marker": marker.to_string(), "path": path}))
        .collect::<Vec<_>>();
    serde_json::to_string_pretty(&serde_json::json!({
        "tool": report.tool,
        "version": report.version,
        "left": report.left,
        "right": report.right,
        "status": report.status,
        "completeness": report.completeness,
        "completely_different": report.completely_different,
        "summary": report.summary,
        "elapsed_ms": report.elapsed_ms,
        "expanded_bytes": report.expanded_bytes,
        "warnings": report.warnings,
        "changed_paths": changed_paths,
    }))
    .unwrap_or_else(|_| "{}".to_string())
}
