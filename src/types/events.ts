/**
 * Internal Tauri Events for zblade
 * 
 * This module defines the event contract between zblade's Rust backend and React frontend.
 * Events flow in one direction: Backend → Frontend (via Tauri's emit)
 * Frontend → Backend communication uses invoke() commands instead.
 * 
 * These types must match the Rust definitions in src-tauri/src/events.rs
 */

/**
 * Event names as constants to prevent typos
 */
export const EventNames = {
  // === Chat & AI Workflow ===

  /** AI chat response completed */
  CHAT_DONE: 'chat-done',

  /** Hook-driven tool approval request */
  APPROVAL_REQUEST: 'approval-request',

  /** Error occurred during chat */
  CHAT_ERROR: 'chat-error',

  /** Tool execution requires user confirmation */
  REQUEST_CONFIRMATION: 'request-confirmation',

  /** Tool execution completed successfully */
  TOOL_EXECUTION_COMPLETED: 'tool-execution-completed',

  /** Command execution completed */
  COMMAND_EXECUTED: 'command-executed',

  // === File Edit Workflow ===

  /** Change successfully applied to disk */
  CHANGE_APPLIED: 'change-applied',

  // === Workspace ===

  /** Request explorer refresh */
  REFRESH_EXPLORER: 'refresh-explorer',

  // === Terminal ===

  /** Terminal reported a cwd change */
  TERMINAL_CWD_CHANGED: 'terminal-cwd-changed',

  // === Documents & Tasks ===

  /** Open ephemeral document (research results, etc) */
  OPEN_EPHEMERAL_DOCUMENT: 'open-ephemeral-document',

  /** Todo list updated by AI for task progress tracking */
  TODO_UPDATED: 'todo_updated',
} as const;

export interface ChatDonePayload {
  finish_reason: string;
}

/**
 * Payload for chat-error event
 */
export interface ChatErrorPayload {
  code: string;
  error?: string | null;
  message?: string | null;
  detail?: string | null;
  i18nKey?: string | null;
  i18nParams?: Record<string, string> | null;
}

export interface ContextLengthExceededPayload {
  message: string;
  token_count: number | null;
  max_tokens: number | null;
  excess: number | null;
  recoverable: boolean;
  recovery_hint: string | null;
  titleKey?: string | null;
  recoverableHintKey?: string | null;
  nonRecoverableHintKey?: string | null;
}

export interface MessageTooLargePayload {
  message: string;
  recovery_hint: string;
  titleKey?: string | null;
  recoveryHintLabelKey?: string | null;
}

/**
 * Payload for request-confirmation event
 */
export interface RequestConfirmationPayload {
  actions: StructuredAction[];
}

export interface ApprovalRequestPayload {
  session_id: string;
  approval_id: string;
  tool_call_id: string;
  tool_name: string;
  arguments: unknown;
  source?: string | null;
  rule_name?: string | null;
  message?: string | null;
  decision?: string | null;
}

export interface StructuredAction {
  id: string;
  command: string;
  description: string;
  actionKind?: 'command' | 'generic_tool';
  descriptionKey?: string | null;
  descriptionParams?: Record<string, string> | null;
  cwd?: string;
  root_command?: string;
  cwd_outside_workspace?: boolean;
  is_generic_tool: boolean;
}

/**
 * Todo item for task progress tracking
 */
export interface TodoItem {
  content: string;      // Imperative form: "Fix authentication bug"
  activeForm: string;   // Present continuous: "Fixing authentication bug"
  status: 'pending' | 'in_progress' | 'completed' | 'cancelled';
}

/**
 * Payload for tool-execution-completed event
 */
export interface ToolExecutionCompletedPayload {
  tool_name: string;
  tool_call_id: string;
  success: boolean;
  skipped?: boolean;
}

