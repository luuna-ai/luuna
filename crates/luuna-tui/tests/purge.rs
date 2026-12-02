//! ADR 0087: `remove-project --purge --confirm` against a mock runtime.
mod support;
use serde_json::json;
use support::{json, run_client, serve, Reply, Request};

const TOKEN: &str = "test-token-0123456789";

fn purged(request: &Request) -> Reply {
    if request.method == "DELETE" {
        return json(json!({
            "purged": "walkthrough",
            "was_removed": false,
            "backup": "/data/backups/purge-walkthrough-20261201T000000000Z",
            "deleted": {"projects": 1, "runs": 2, "events": 9},
            "moved": ["project-records/walkthrough", "worktrees/run-1"],
            "kept_checkouts": [{"repository_id": "app", "local_path": "/srv/app"}],
            "repository_store": {"repository_id": "app", "local_path": "/srv/app"},
        }));
    }
    json(json!({}))
}

#[test]
fn purge_needs_confirm_sends_the_confirmed_delete_and_says_what_stays() {
    let directory = tempfile::tempdir().unwrap();
    let mock = serve(purged);
    let (code, _, err) = run_client(
        &["remove-project", "walkthrough", "--purge"],
        &mock.url(),
        Some(TOKEN),
        "",
        directory.path(),
    );
    assert_ne!(code, 0);
    assert!(err.contains("--purge --confirm"), "{err}");
    assert!(err.contains("backup"), "{err}");
    assert!(err.contains("not touched"), "{err}");
    assert!(mock.take().iter().all(|r| r.method != "DELETE"));

    let (code, out, err) = run_client(
        &["remove-project", "walkthrough", "--purge", "--confirm"],
        &mock.url(),
        Some(TOKEN),
        "",
        directory.path(),
    );
    assert_eq!(code, 0, "{err}");
    let deleted: Vec<_> = mock
        .take()
        .into_iter()
        .filter(|r| r.method == "DELETE")
        .collect();
    assert_eq!(deleted.len(), 1);
    assert_eq!(deleted[0].path, "/api/v1/projects/walkthrough");
    assert_eq!(deleted[0].query, "purge=true&confirm=walkthrough");
    assert!(
        out.contains("Purged project walkthrough; its records are deleted for good."),
        "{out}"
    );
    assert!(
        out.contains("Deleted 12 rows (2 runs) and moved 2 folders into the backup."),
        "{out}"
    );
    assert!(
        out.contains(
            "Backup of everything deleted: /data/backups/purge-walkthrough-20261201T000000000Z"
        ),
        "{out}"
    );
    assert!(out.contains("Not touched: app at /srv/app"), "{out}");
    assert!(
        out.contains("Tickets, memory and prompts in /srv/app/.luuna stay there."),
        "{out}"
    );
}
