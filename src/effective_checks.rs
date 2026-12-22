use serde_json::{Value, json};

#[derive(PartialEq)]
struct Context<'a> {
    app: &'a str,
    workflow: &'a str,
    event: &'a str,
    name: &'a str,
}

fn identity<'a>(node: &'a Value, sha: &str) -> Option<(Context<'a>, u64)> {
    let suite = &node["checkSuite"];
    if suite["commit"]["oid"] != sha {
        return None;
    }
    let run = &suite["workflowRun"];
    let key = Context {
        app: suite["app"]["id"].as_str()?,
        workflow: run["workflow"]["id"].as_str()?,
        event: run["event"].as_str()?,
        name: node["name"].as_str()?,
    };
    Some((key, run["runNumber"].as_u64()?))
}

fn replaced(cancelled: &Value, nodes: &[Value], sha: &str) -> bool {
    let Some((key, number)) = identity(cancelled, sha) else {
        return false;
    };
    nodes.iter().any(|node| {
        node["__typename"] == "CheckRun"
            && node["status"] == "COMPLETED"
            && node["conclusion"] == "SUCCESS"
            && identity(node, sha).is_some_and(|(other, later)| other == key && later > number)
    })
}

fn acceptable(node: &Value) -> bool {
    match node["__typename"].as_str() {
        Some("StatusContext") => node["state"] == "SUCCESS",
        Some("CheckRun") => {
            node["status"] == "COMPLETED"
                && matches!(
                    node["conclusion"].as_str(),
                    Some("SUCCESS" | "SKIPPED" | "NEUTRAL" | "CANCELLED")
                )
        }
        _ => false,
    }
}

pub(crate) fn annotate(checks: &mut Value, contexts: &Value, sha: &str, state: &str) {
    checks["effectiveState"] = json!(state);
    checks["supersededCancellations"] = Value::Null;
    let Some(nodes) = contexts["nodes"].as_array() else {
        return;
    };
    if contexts["totalCount"] != nodes.len() || contexts["pageInfo"]["hasNextPage"] != false {
        return;
    }
    let cancelled: Vec<_> = nodes
        .iter()
        .filter(|n| n["conclusion"] == "CANCELLED")
        .collect();
    let count = cancelled.iter().filter(|n| replaced(n, nodes, sha)).count();
    checks["supersededCancellations"] = json!(count);
    let failure = checks["rollupState"] == "FAILURE" || checks["state"] == "FAILURE";
    let fully_replaced = count > 0 && count == cancelled.len();
    if failure && fully_replaced && nodes.iter().all(acceptable) {
        checks["effectiveState"] = json!("passing");
    }
}
