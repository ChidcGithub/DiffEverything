pub fn render(report: &crate::model::DiffReport) -> String {
    let mut value = match serde_json::to_value(report) {
        Ok(value) => value,
        Err(_) => return "{}".to_string(),
    };
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "verdict".to_string(),
            serde_json::Value::String(report.verdict_key().to_string()),
        );
    }
    serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string())
}

pub fn render_summary(report: &crate::model::DiffReport) -> String {
    let changed_paths = crate::render::changed_entries(&report.root)
        .into_iter()
        .map(|(marker, path)| serde_json::json!({"marker": marker.to_string(), "path": path}))
        .collect::<Vec<_>>();
    serde_json::to_string_pretty(&serde_json::json!({
        "schema_version": report.schema_version,
        "tool": report.tool,
        "version": report.version,
        "left": report.left,
        "right": report.right,
        "status": report.status,
        "completeness": report.completeness,
        "completely_different": report.completely_different,
        "difference_ratio": report.difference_ratio,
        "verdict": report.verdict_key(),
        "summary": report.summary,
        "elapsed_ms": report.elapsed_ms,
        "expanded_bytes": report.expanded_bytes,
        "warnings": report.warnings,
        "changed_paths": changed_paths,
    }))
    .unwrap_or_else(|_| "{}".to_string())
}

#[cfg(test)]
#[path = "../../tests/unit/render_json.rs"]
mod tests;
