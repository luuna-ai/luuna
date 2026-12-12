//! Ticket categories (ADR 0109). A ticket's category says how much process
//! its work needs: a bug is reproduced and fixed, a chore is changed and
//! checked, a feature is planned briefly and built. The category is derived
//! from fields Missions already stores, the `type` and the labels, so no
//! record format changes and every existing record keeps its bytes.
use crate::{Ticket, TicketType};
use serde::{Deserialize, Serialize};

/// The label that marks a ticket whose work needs no code: verify and close,
/// a duplicate to fold, or a decision only a person makes.
pub const NO_CODE_LABEL: &str = "no-code";

/// The labels that set a category on a `task` (or override `bug` and
/// `feature`), in the order they are tried.
pub const CATEGORY_LABELS: [(&str, TicketCategory); 6] = [
    (NO_CODE_LABEL, TicketCategory::NoCode),
    ("docs", TicketCategory::Docs),
    ("test", TicketCategory::Test),
    ("ci", TicketCategory::Test),
    ("chore", TicketCategory::Chore),
    ("refactor", TicketCategory::Chore),
];

/// The label Luuna's own defect reports carry (`lu tickets new-issue --type
/// bug --labels dogfood`); an older `task` with it is a bug report.
pub const DOGFOOD_LABEL: &str = "dogfood";

/// The label of a ticket that unblocks the runtime's own queue (luuna-eef8).
pub const PIPELINE_LABEL: &str = "pipeline";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TicketCategory {
    /// Something is wrong: reproduce it with a failing test, fix the cause.
    Bug,
    /// New behaviour: a short plan, then build it.
    Feature,
    /// A change with no new behaviour (refactor, cleanup, config, upkeep).
    Chore,
    /// Documentation only.
    Docs,
    /// Tests or check infrastructure only.
    Test,
    /// No code: a person verifies, folds or decides. Never scouted.
    NoCode,
    /// A parent of other tickets. Never scouted by the steward.
    Epic,
    /// A `task` with no category label: the full workflow, as before.
    Task,
}

impl TicketCategory {
    pub const ALL: [TicketCategory; 8] = [
        Self::Bug,
        Self::Feature,
        Self::Chore,
        Self::Docs,
        Self::Test,
        Self::NoCode,
        Self::Epic,
        Self::Task,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Bug => "bug",
            Self::Feature => "feature",
            Self::Chore => "chore",
            Self::Docs => "docs",
            Self::Test => "test",
            Self::NoCode => "no-code",
            Self::Epic => "epic",
            Self::Task => "task",
        }
    }

    /// Derive the category from a Missions `type` and labels:
    /// 1. an epic is an epic, whatever its labels;
    /// 2. the first category label found (`no-code`, `docs`, `test`/`ci`,
    ///    `chore`/`refactor`) decides;
    /// 3. otherwise `bug` and `feature` are themselves;
    /// 4. a `task` labelled `dogfood` is a bug report;
    /// 5. any other `task` keeps the full workflow.
    pub fn of(ticket_type: TicketType, labels: &[String]) -> Self {
        if ticket_type == TicketType::Epic {
            return Self::Epic;
        }
        if let Some((_, category)) = CATEGORY_LABELS
            .iter()
            .find(|(label, _)| labels.iter().any(|l| l == label))
        {
            return *category;
        }
        match ticket_type {
            TicketType::Bug => Self::Bug,
            TicketType::Feature => Self::Feature,
            TicketType::Epic => Self::Epic,
            TicketType::Task if labels.iter().any(|l| l == DOGFOOD_LABEL) => Self::Bug,
            TicketType::Task => Self::Task,
        }
    }

    /// Whether a writer may ever be asked to implement this ticket. No-code
    /// tickets and epics wait for a person or for their children.
    pub fn needs_code(&self) -> bool {
        !matches!(self, Self::NoCode | Self::Epic)
    }

    /// The short playbook the writer receives ahead of the ticket, sized to
    /// the category. `Task` and `Epic` add nothing.
    pub fn playbook(&self) -> Option<&'static str> {
        match self {
            Self::Bug => Some(
                "Workflow: bug. First write or extend a test that fails because of this bug. \
                 Then fix the cause, keep the change as small as the fix needs, and make \
                 that test pass. Do not redesign or refactor nearby code.",
            ),
            Self::Feature => Some(
                "Workflow: feature. Decide the approach in a few lines before you edit, then \
                 build it with tests for each acceptance criterion. Stay inside the \
                 ticket's scope.",
            ),
            Self::Chore => Some(
                "Workflow: chore. Make the change directly and run the checks. It must not \
                 change behaviour; if it seems to need new behaviour, stop and say so.",
            ),
            Self::Docs => Some(
                "Workflow: docs. Change documentation only and check every command, path \
                 and name you write against the code. Do not change code.",
            ),
            Self::Test => Some(
                "Workflow: test. Fix or add the tests and checks the ticket names. Change \
                 product code only if a test exposes a real bug, and say so.",
            ),
            Self::NoCode | Self::Epic | Self::Task => None,
        }
    }
}

impl Ticket {
    /// This ticket's category (ADR 0109), derived from its type and labels.
    pub fn category(&self) -> TicketCategory {
        TicketCategory::of(self.ticket_type, &self.labels)
    }

    /// Whether the ticket is in the pipeline lane (luuna-eef8): labelled
    /// `pipeline`, or a P0 `dogfood` report. Fixes to the runtime's own flow
    /// are scouted, approved and implemented before other tickets.
    pub fn in_pipeline_lane(&self) -> bool {
        let has = |label: &str| self.labels.iter().any(|l| l == label);
        has(PIPELINE_LABEL) || (self.priority == 0 && has(DOGFOOD_LABEL))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(kind: &str, labels: &[&str]) -> TicketCategory {
        TicketCategory::of(
            TicketType::parse(kind).unwrap(),
            &labels.iter().map(|l| l.to_string()).collect::<Vec<_>>(),
        )
    }

    #[test]
    fn types_map_to_their_own_category() {
        assert_eq!(of("bug", &[]), TicketCategory::Bug);
        assert_eq!(of("feature", &["runtime"]), TicketCategory::Feature);
        assert_eq!(of("epic", &[]), TicketCategory::Epic);
        assert_eq!(of("task", &[]), TicketCategory::Task);
    }

    #[test]
    fn category_labels_win_over_the_type_but_not_over_epic() {
        assert_eq!(of("task", &["docs"]), TicketCategory::Docs);
        assert_eq!(of("bug", &["test"]), TicketCategory::Test);
        assert_eq!(of("task", &["ci"]), TicketCategory::Test);
        assert_eq!(of("task", &["refactor"]), TicketCategory::Chore);
        assert_eq!(of("feature", &["no-code"]), TicketCategory::NoCode);
        assert_eq!(of("task", &["docs", "no-code"]), TicketCategory::NoCode);
        assert_eq!(of("epic", &["chore", "no-code"]), TicketCategory::Epic);
    }

    #[test]
    fn a_dogfood_task_is_a_bug_report() {
        assert_eq!(of("task", &["dogfood", "runtime"]), TicketCategory::Bug);
        assert_eq!(of("task", &["dogfood", "chore"]), TicketCategory::Chore);
    }

    #[test]
    fn only_code_categories_reach_a_writer_and_carry_a_playbook() {
        for category in TicketCategory::ALL {
            let code = category.needs_code();
            assert_eq!(
                code,
                !matches!(category, TicketCategory::NoCode | TicketCategory::Epic)
            );
            if !code {
                assert!(category.playbook().is_none());
            }
        }
        assert!(TicketCategory::Bug.playbook().unwrap().contains("fails"));
        assert!(TicketCategory::Task.playbook().is_none());
    }

    #[test]
    fn names_round_trip_through_serde() {
        for category in TicketCategory::ALL {
            let json = serde_json::to_value(category).unwrap();
            assert_eq!(json, category.as_str());
        }
    }

    #[test]
    fn the_pipeline_lane_is_the_pipeline_label_or_a_p0_dogfood_report() {
        let lane = |priority: u8, labels: &[&str]| {
            Ticket {
                schema_version: crate::SCHEMA_VERSION.into(),
                id: "ticket-1".into(),
                project_id: "project".into(),
                revision: 1,
                source: crate::TicketSource::LuunaSqliteTemporary,
                title: "t".into(),
                intent: "i".into(),
                acceptance_criteria: vec![],
                repository_ids: vec!["app".into()],
                purpose: Default::default(),
                ticket_type: TicketType::Bug,
                priority,
                labels: labels.iter().map(|l| l.to_string()).collect(),
                status: Default::default(),
                created_at: String::new(),
                updated_at: String::new(),
            }
            .in_pipeline_lane()
        };
        assert!(lane(2, &["pipeline"]));
        assert!(lane(4, &["runtime", "pipeline"]));
        assert!(lane(0, &["dogfood"]));
        assert!(!lane(1, &["dogfood"]));
        assert!(!lane(0, &["runtime"]));
        assert!(!lane(0, &[]));
    }
}
