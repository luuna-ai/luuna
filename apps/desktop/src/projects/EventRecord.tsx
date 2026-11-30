import type { EventEnvelope } from "@luuna/api-client";
import { Output, ScrollArea, StatusLine, Timeline } from "@luuna/ui";

/**
 * A durable event record as a labelled, focusable scroll region of timeline steps, one per
 * event; each step folds its payload. A payload's `warning` (for example an agent that runs without
 * the OS sandbox, ADR 0072) is shown above it, never only inside the folded JSON.
 */
const warningOf = (payload: unknown) => {
  const warning = payload && typeof payload === "object" ? (payload as { warning?: unknown }).warning : undefined;
  return typeof warning === "string" ? warning : "";
};

export function EventRecord({ label, events }: { label: string; events: readonly EventEnvelope[] }) {
  return <ScrollArea label={label} maxHeight="scroll">
    <Timeline aria-label="Project events" items={events.map((event) => ({
      id: event.event_id, time: event.timestamp, dateTime: event.timestamp, title: <><span className="event-number">{event.sequence}</span> <span>{event.type}</span></>,
      body: <>
        {warningOf(event.payload) && <StatusLine className="warning">{warningOf(event.payload)}</StatusLine>}
        <Output>{JSON.stringify(event.payload, null, 2)}</Output>
      </>,
    }))} />
  </ScrollArea>;
}
