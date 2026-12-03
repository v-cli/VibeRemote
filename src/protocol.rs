use serde_json::{json, Value};
use std::io::{self, Write};
use viberemote_core::error::Error;

pub const VERSION: &str = "2.0";
pub const TOOL_VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn envelope(request_id: &str, result: &Result<Value, Error>) -> Value {
    match result {
        Ok(data) => json!({
            "protocolVersion":VERSION,"tool":"vr","toolVersion":TOOL_VERSION,
            "requestId":request_id,"ok":true,"data":data,"warnings":[],"error":null
        }),
        Err(error) => json!({
            "protocolVersion":VERSION,"tool":"vr","toolVersion":TOOL_VERSION,
            "requestId":request_id,"ok":false,"data":null,"warnings":[],
            "error":{"code":error.code,"message":error.message,"retryable":error.retryable,"details":error.details.as_deref().cloned().unwrap_or_else(|| json!({}))}
        }),
    }
}

fn safe_label(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or("?")
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn write_identity_list(out: &mut impl Write, identities: &[Value], online: bool) -> io::Result<()> {
    if identities.is_empty() {
        return writeln!(out, "No paired projects.");
    }
    for item in identities {
        let pair = &item["pair"];
        writeln!(out, "{}", safe_label(&pair["name"]))?;
        writeln!(
            out,
            "  {} -> {}",
            safe_label(&pair["privateRoot"]),
            safe_label(&pair["gitRoot"])
        )?;
        if !item["error"].is_null() {
            writeln!(
                out,
                "  Unavailable: {}",
                safe_label(&item["error"]["message"])
            )?;
            continue;
        }
        let author = &item["author"];
        let (identity, suffix) = if !author["binding"].is_null() {
            (&author["binding"], "VR binding")
        } else {
            (
                &author["repositoryLocal"],
                "repository config only; not bound in VR",
            )
        };
        if identity["name"].is_null() && identity["email"].is_null() {
            writeln!(
                out,
                "  Author: not bound (no repository-local author; global Git config not read)"
            )?;
        } else {
            writeln!(
                out,
                "  Author: {} <{}> ({suffix})",
                safe_label(&identity["name"]),
                safe_label(&identity["email"])
            )?;
        }
        if let Some(remotes) = item["remotes"].as_array() {
            if remotes.is_empty() {
                writeln!(out, "  No remotes.")?;
            }
            for remote in remotes {
                for direction in ["fetch", "push"] {
                    let route = &remote[direction];
                    let endpoint = if route["endpoint"].is_null() {
                        safe_label(&route["transport"])
                    } else {
                        format!(
                            "{}/{}",
                            safe_label(&route["endpoint"]["owner"]),
                            safe_label(&route["endpoint"]["repository"])
                        )
                    };
                    write!(
                        out,
                        "  {} {direction}: {endpoint}",
                        safe_label(&remote["remote"])
                    )?;
                    if !route["account"].is_null() {
                        write!(out, " -> {}", safe_label(&route["account"]["login"]))?;
                    }
                    write!(out, " [{}]", safe_label(&route["status"]))?;
                    if online {
                        let auth = &route["authentication"];
                        write!(out, " [{}]", safe_label(&auth["status"]))?;
                        if !auth["actualLogin"].is_null()
                            && auth["actualLogin"] != route["account"]["login"]
                        {
                            write!(out, " (actual: {})", safe_label(&auth["actualLogin"]))?;
                        }
                    }
                    writeln!(out)?;
                }
            }
        }
        if let Some(orphaned) = item["orphanedBindings"].as_array() {
            for route in orphaned {
                writeln!(
                    out,
                    "  {} {}: {} [remote-missing]",
                    safe_label(&route["remote"]),
                    safe_label(&route["direction"]),
                    safe_label(&route["account"])
                )?;
            }
        }
    }
    Ok(())
}

/// Summaries are for people only; --json always retains the full stable envelope.
fn write_summary(out: &mut impl Write, value: &Value) -> io::Result<bool> {
    if value["source"] == "github" && value["installed"] == false {
        let current = safe_label(&value["current"]);
        let channel = safe_label(&value["channel"]);
        match value["status"].as_str() {
            Some("updateAvailable") => writeln!(
                out,
                "New official VR release: {} (installed: {current}, channel: {channel}). Nothing was installed.",
                safe_label(&value["latest"])
            )?,
            Some("noEligibleRelease") => writeln!(
                out,
                "No official VR releases found for the {channel} channel (installed: {current})."
            )?,
            Some("upToDate") => writeln!(
                out,
                "No newer official VR release (installed: {current}, channel: {channel})."
            )?,
            _ => return Ok(false),
        }
        return Ok(true);
    }
    if let Some(identities) = value.get("identities").and_then(Value::as_array) {
        write_identity_list(out, identities, value["onlineRequested"] == true)?;
        return Ok(true);
    }
    if let Some(plans) = value.get("plans").and_then(Value::as_array) {
        if plans.is_empty() {
            writeln!(out, "No saved plans.")?;
        }
        for plan in plans {
            writeln!(
                out,
                "{}  {}  {}  {}",
                safe_label(&plan["id"]),
                safe_label(&plan["createdAt"]),
                safe_label(&plan["pairName"]),
                plan.get("action")
                    .map(safe_label)
                    .unwrap_or_else(|| safe_label(&plan["direction"]))
            )?;
        }
        if let Some(offset) = value["nextOffset"].as_u64() {
            writeln!(out, "Next page: --offset {offset}")?;
        }
        if let Some(bytes) = value["operationBytes"].as_u64() {
            writeln!(
                out,
                "Saved plans: {} bytes; retained operations: {bytes} bytes",
                value["savedPlanBytes"]
            )?;
        }
        return Ok(true);
    }
    if let Some(checks) = value.get("checks").and_then(Value::as_array) {
        writeln!(
            out,
            "Doctor: {}",
            if value["healthy"] == true {
                "healthy"
            } else {
                "needs attention"
            }
        )?;
        for check in checks {
            writeln!(
                out,
                "{}: {}",
                safe_label(&check["id"]),
                if check["ok"] == true { "ok" } else { "failed" }
            )?;
        }
        if let Some(pairs) = value["pairs"].as_array() {
            for item in pairs.iter().filter(|p| p["healthy"] == false) {
                writeln!(
                    out,
                    "{}: {}",
                    safe_label(&item["pair"]["name"]),
                    safe_label(&item["error"]["message"])
                )?;
            }
        }
        return Ok(true);
    }
    if let Some(pairs) = value.get("pairs").and_then(Value::as_array) {
        if pairs.is_empty() {
            writeln!(out, "No pairs.")?;
        }
        for item in pairs {
            let pair = item.get("pair").unwrap_or(item);
            let health = item
                .get("healthy")
                .and_then(Value::as_bool)
                .map(|ok| if ok { "healthy" } else { "needs attention" })
                .unwrap_or("");
            writeln!(
                out,
                "{}  {}  {}",
                safe_label(&pair["id"]),
                safe_label(&pair["name"]),
                health
            )?;
        }
        return Ok(true);
    }
    Ok(false)
}

pub fn emit(json_mode: bool, request_id: &str, result: &Result<Value, Error>) -> io::Result<()> {
    if json_mode {
        let mut out = io::stdout().lock();
        serde_json::to_writer(&mut out, &envelope(request_id, result))?;
        writeln!(out)
    } else {
        match result {
            Ok(value) => {
                let mut out = io::stdout().lock();
                if !write_summary(&mut out, value)? {
                    serde_json::to_writer_pretty(&mut out, value)?;
                    writeln!(out)?;
                }
                Ok(())
            }
            Err(error) => writeln!(
                io::stderr().lock(),
                "vr: {:?}: {}",
                error.code,
                error.message
            ),
        }
    }
}
