// Typed local-ticket data layer: list (optionally filtered by flow), bounded
// detail read, create, patch and delete. All calls go through the command
// bridge so the Tickets screen works inside the Tauri shell and in a browser
// preview.

import { invoke } from './bridge';
import type { Ticket, TicketInput, TicketPatch } from './types';

export function listTickets(runId?: string): Promise<Ticket[]> {
  return invoke<Ticket[]>('list_tickets', { runId: runId ?? null });
}

export function getTicket(id: string): Promise<Ticket> {
  return invoke<Ticket>('get_ticket', { id });
}

export function createTicket(input: TicketInput): Promise<Ticket> {
  return invoke<Ticket>('create_ticket', { input });
}

export function updateTicket(id: string, patch: TicketPatch): Promise<Ticket> {
  return invoke<Ticket>('update_ticket', { id, patch });
}

export function deleteTicket(id: string): Promise<void> {
  return invoke<void>('delete_ticket', { id });
}
