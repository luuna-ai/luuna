//! Right-sized workflows per ticket category (ADR 0109). The category comes
//! from the ticket (`luuna_domain::TicketCategory`); this module turns it
//! into the scouting a plan gets and how many criteria the scouts may add.
//! A feature, an uncategorized task and an epic keep the full scouting of
//! ADR 0103; a bug gets the two scouts that find the code and the test that
//! reproduces it; a chore, docs or test ticket gets one scout and no added
//! criteria. A no-code ticket is never scouted.
use crate::scout_schema::{DEFAULT_SCOUTS, MAX_PLAN_CRITERIA, MAX_SCOUTS};
use luuna_domain::TicketCategory;

/// How much process one category gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Route {
    /// Scout areas in the order this category needs them; every area of
    /// `scout_schema::AREAS` appears once, so an explicit `scouts` count
    /// still takes the most useful ones first.
    pub areas: [&'static str; 4],
    /// Scouts started when a request names no count.
    pub default_scouts: u32,
    /// Criteria the scouts may add to the ticket's own acceptance criteria.
    pub extra_criteria: usize,
}

const FULL: [&str; 4] = ["code-paths", "expertise", "tests-checks", "risks"];
const DEFECT: [&str; 4] = ["code-paths", "tests-checks", "risks", "expertise"];
const TESTS: [&str; 4] = ["tests-checks", "code-paths", "risks", "expertise"];

pub(crate) fn route(category: TicketCategory) -> Route {
    match category {
        TicketCategory::Feature | TicketCategory::Task | TicketCategory::Epic => Route {
            areas: FULL,
            default_scouts: DEFAULT_SCOUTS,
            extra_criteria: MAX_PLAN_CRITERIA,
        },
        TicketCategory::Bug => Route {
            areas: DEFECT,
            default_scouts: 2,
            extra_criteria: 3,
        },
        TicketCategory::Test => Route {
            areas: TESTS,
            default_scouts: 1,
            extra_criteria: 0,
        },
        TicketCategory::Chore | TicketCategory::Docs | TicketCategory::NoCode => Route {
            areas: FULL,
            default_scouts: 1,
            extra_criteria: 0,
        },
    }
}

impl Route {
    /// The areas to scout: the requested count (already checked against
    /// `MAX_SCOUTS`), or this category's default, in this category's order.
    pub(crate) fn scout_areas(&self, requested: Option<u32>) -> Vec<&'static str> {
        let count = requested.unwrap_or(self.default_scouts).min(MAX_SCOUTS) as usize;
        self.areas.iter().take(count).copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scout_schema::AREAS;
    use std::collections::BTreeSet;

    #[test]
    fn every_route_orders_every_known_area_once() {
        let known: BTreeSet<&str> = AREAS.iter().map(|(area, _)| *area).collect();
        for category in TicketCategory::ALL {
            let route = route(category);
            let areas: BTreeSet<&str> = route.areas.iter().copied().collect();
            assert_eq!(areas, known, "{category:?}");
            assert!((1..=MAX_SCOUTS).contains(&route.default_scouts));
        }
    }

    #[test]
    fn features_and_plain_tasks_keep_the_full_scouting() {
        for category in [TicketCategory::Feature, TicketCategory::Task] {
            assert_eq!(
                route(category).scout_areas(None),
                ["code-paths", "expertise", "tests-checks"]
            );
            assert_eq!(route(category).extra_criteria, MAX_PLAN_CRITERIA);
        }
    }

    #[test]
    fn smaller_categories_get_fewer_scouts_and_criteria() {
        let bug = route(TicketCategory::Bug);
        assert_eq!(bug.scout_areas(None), ["code-paths", "tests-checks"]);
        assert_eq!(bug.extra_criteria, 3);
        for category in [TicketCategory::Chore, TicketCategory::Docs] {
            assert_eq!(route(category).scout_areas(None), ["code-paths"]);
            assert_eq!(route(category).extra_criteria, 0);
        }
        assert_eq!(
            route(TicketCategory::Test).scout_areas(None),
            ["tests-checks"]
        );
    }

    #[test]
    fn an_explicit_count_takes_the_category_order() {
        assert_eq!(
            route(TicketCategory::Bug).scout_areas(Some(4)),
            ["code-paths", "tests-checks", "risks", "expertise"]
        );
        assert_eq!(
            route(TicketCategory::Chore).scout_areas(Some(2)),
            ["code-paths", "expertise"]
        );
    }
}
