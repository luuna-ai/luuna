use crate::{Approval, PlanRevision};

#[test]
fn repair_allowance_is_hash_bound_and_preserves_legacy_defaults() {
    let plan: PlanRevision =
        serde_json::from_str(include_str!("../../../fixtures/domain/plan.valid.json")).unwrap();
    assert_eq!(plan.repair_allowance(2), 2);
    assert!(!serde_json::to_value(&plan)
        .unwrap()
        .as_object()
        .unwrap()
        .contains_key("max_task_repairs"));
    let approval: Approval =
        serde_json::from_str(include_str!("../../../fixtures/domain/approval.valid.json")).unwrap();
    let mut raised = plan.clone();
    raised.max_task_repairs = Some(5);
    let raised = raised.seal().unwrap();
    assert_eq!(raised.repair_allowance(2), 5);
    assert_ne!(raised.hash, plan.hash);
    assert!(approval.authorize(&raised).is_err());
    let mut disabled = raised;
    disabled.max_task_repairs = Some(0);
    assert_eq!(disabled.repair_allowance(2), 0);
}
