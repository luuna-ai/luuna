//! Durable admission retry, never an additional source of approval authority.
use crate::{writer, AppState};
use luuna_domain::RunState;
use serde_json::Value;
use std::time::Duration;

pub(crate) fn start(state: &AppState) {
    let mut idle = state.clone();
    let ownership = std::sync::Arc::downgrade(idle._owner_lock.as_ref().unwrap());
    // An idle timer is not a runtime owner. In particular, dropping the router
    // must allow an immediate reopen, not just one after the next timer tick.
    idle._owner_lock = None;
    tokio::spawn(async move {
        loop {
            let Some(owner) = ownership.upgrade() else {
                return;
            };
            let mut state = idle.clone();
            state._owner_lock = Some(owner);
            if state.shutting_down() {
                return;
            }
            let pending = {
                let store = match state.store.lock() {
                    Ok(store) => store,
                    Err(_) => return,
                };
                let mut pending = Vec::new();
                for run in store.runs().unwrap_or_default() {
                    if run.state != RunState::PlanReady {
                        continue;
                    }
                    let events = store.events_after(&run.id, 0).unwrap_or_default();
                    let mut intent = None;
                    for event in events {
                        match event.event_type.as_str() {
                            "plan.approval_deferred" => {
                                // The first request owns the FIFO position;
                                // later requests can update provider/model.
                                let timestamp = intent
                                    .as_ref()
                                    .map(|(time, _): &(String, Value)| time.clone())
                                    .unwrap_or(event.timestamp);
                                intent = Some((timestamp, event.payload));
                            }
                            "plan.approval_deferred_stopped" => intent = None,
                            _ => {}
                        }
                    }
                    if let Some((timestamp, intent)) = intent {
                        // The pipeline lane goes first (luuna-eef8), then FIFO.
                        let later = !crate::lane::run_in_lane(&store, &run);
                        pending.push((later, timestamp, run.id, intent));
                    }
                }
                pending.sort_by(|a, b| (a.0, &a.1, &a.2).cmp(&(b.0, &b.1, &b.2)));
                pending
            };
            for (_, _, run_id, intent) in pending {
                if state.shutting_down() {
                    return;
                }
                let Some(plan_id) = intent["plan_id"].as_str() else {
                    continue;
                };
                let keep = if intent["kind"] == "policy" {
                    match serde_json::from_value(intent["settings"].clone()) {
                        Ok(settings) => {
                            match crate::approval_policy::try_approve_with(
                                &state, plan_id, settings,
                            )
                            .await
                            {
                                Ok(Some(outcome)) => outcome.approved || outcome.deferred,
                                _ => false,
                            }
                        }
                        Err(_) => false,
                    }
                } else if intent["kind"] == "person" {
                    match serde_json::from_value(intent["request"].clone()) {
                        Ok(request) => {
                            match writer::record_approval(
                                &state,
                                plan_id,
                                request,
                                writer::PolicyApproval::default(),
                            )
                            .await
                            {
                                Ok(_) => true,
                                Err(error) => error.1.starts_with("approval_capacity:"),
                            }
                        }
                        Err(_) => false,
                    }
                } else {
                    false
                };
                if !keep {
                    if let Ok(mut store) = state.store.lock() {
                        let _ = store.append_event(
                            &run_id,
                            "plan.approval_deferred_stopped",
                            serde_json::json!({
                                "reason": "current approval gates no longer authorize this request; inspect the current plan and policy and request approval again"
                            }),
                        );
                    }
                }
            }
            // Work in progress owns the lock, and drivers spawned above inherit
            // it. The sleeping service itself must not retain that ownership.
            drop(state);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
}
