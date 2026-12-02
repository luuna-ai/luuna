import { expect, test } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import type { Ticket } from "@luuna/api-client";
import { TicketCard } from "../Workflows";
import { noActions, ticket } from "./fixtures.test-support";

// Closing and reopening a ticket from its panel (ADR 0082): only a Missions ticket has the control,
// and a closed ticket offers to reopen it and says it is closed.
const render = (shown: Ticket) => renderToStaticMarkup(<TicketCard ticket={shown} revisions={[]} snapshots={new Map()} diffs={{}} logs={{}} busy={false} connected actions={noActions} />);
const missions: Ticket = { ...ticket, source: "missions", revision: 3 };

test("an open Missions ticket offers to close it, and says the revision advances", () => {
  const html = render(missions);
  expect(html).toContain('data-capability="tickets.close"');
  expect(html).not.toContain('data-capability="tickets.reopen"');
  expect(html).toContain("Reason for closing (optional)");
  expect(html).toContain("Closing advances the ticket to r4");
  expect(html).not.toContain("· closed");
});

test("a closed Missions ticket offers to reopen it and shows its status", () => {
  const html = render({ ...missions, status: "closed" });
  expect(html).toContain('data-capability="tickets.reopen"');
  expect(html).not.toContain('data-capability="tickets.close"');
  expect(html).toContain("ticket r3 · missions · closed");
  expect(html).toContain("comes back blocked while one of its own blockers is still open");
  expect(render({ ...missions, status: "in_progress" })).toContain("ticket r3 · missions · in progress");
});

test("a legacy ticket has neither control", () => {
  const html = render(ticket);
  expect(html).not.toContain('data-capability="tickets.close"');
  expect(html).not.toContain('data-capability="tickets.reopen"');
});
