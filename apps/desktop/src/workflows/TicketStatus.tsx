import { useState } from "react";
import type { Ticket } from "@luuna/api-client";
import { MAX_TICKET_STATUS_REASON_BYTES } from "@luuna/api-client";
import { Button, Disclosure, FormFooter, Stack, TextField } from "@luuna/ui";
import { utf8Bytes } from "../failures";
import { ByteCount } from "./PlanReview";

/**
 * Closes or reopens a Missions ticket through the runtime, with an optional reason (ADR 0082).
 * The runtime changes the Missions record and reconciles it, so the revision advances and plans
 * made for the earlier revision are stale. A legacy ticket has no Missions record and no control.
 */
export function TicketStatusControl({ ticket, busy, onClose, onReopen }: { ticket: Ticket; busy: boolean; onClose: (reason: string) => void; onReopen: (reason: string) => void }) {
  const [reason, setReason] = useState("");
  if (ticket.source !== "missions") return null;
  const closed = ticket.status === "closed";
  const trimmed = reason.trim();
  const bytes = utf8Bytes(trimmed);
  const tooLong = bytes > MAX_TICKET_STATUS_REASON_BYTES;
  const hint = closed
    ? `Reopening advances the ticket to r${ticket.revision + 1}. Home and the board show it again; it comes back blocked while one of its own blockers is still open.`
    : `Closing advances the ticket to r${ticket.revision + 1}, so its plans are stale. Home and the board leave closed tickets out; reopen it here to plan it again.`;
  return <Disclosure className="ticket-status" summary={closed ? "Reopen ticket" : "Close ticket"}>
    <Stack gap={1}>
      <TextField label={closed ? "Reason for reopening (optional)" : "Reason for closing (optional)"} value={reason} onChange={(event) => setReason(event.target.value)} aria-describedby={`status-reason-bytes-${ticket.id}`} />
      <ByteCount id={`status-reason-bytes-${ticket.id}`} bytes={bytes} limit={MAX_TICKET_STATUS_REASON_BYTES} />
    </Stack>
    <FormFooter hint={hint}>
      {closed
        ? <Button disabled={busy || tooLong} data-capability="tickets.reopen" onClick={() => onReopen(trimmed)}>Reopen ticket</Button>
        : <Button disabled={busy || tooLong} data-capability="tickets.close" onClick={() => onClose(trimmed)}>Close ticket</Button>}
    </FormFooter>
  </Disclosure>;
}
