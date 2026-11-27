# MCP servers, ACP agents, and Symbols Index

Blade supports external tools through **Model Context Protocol (MCP)** and conversations run by external agents through **Agent Client Protocol (ACP)**. Configure both in **Settings → MCP / ACP**. These integrations run on the local desktop.

An MCP server adds tools and context to Blade's own conversations. An ACP agent runs its own conversation, model and tools; its settings and permissions come from that agent. The native model picker does not choose an ACP agent's model.

## Add an MCP server

1. Open a project, then **Settings → MCP / ACP → MCP servers**. Add a server and give it a recognisable name.
2. Choose **stdio** for an installed program, or **Streamable HTTP** for a server URL.
3. For stdio, enter the executable and each argument separately. This is not a shell command field. The default working directory is the current workspace. For HTTP, enter the server's MCP endpoint, not its website.
4. Add any required environment variables or HTTP headers. Use credential references for secrets; their values are stored in the operating system's credential store. A locked or unavailable credential store prevents operations that need it.
5. Enable the entry and save. Workspace settings can disable an entry without deleting its machine-wide definition.
6. Test the connection and review the exact launch or connection details. A successful test checks protocol negotiation; it does not keep a connection open or approve future tool calls.
7. Connect the server. Inspect its tools in Settings. You can refresh the catalog or disconnect there.

Saving a definition does not start a program. Remembering an approved MCP launch allows that same configuration to reconnect in that workspace. Changing the command, credentials or other approved launch details requires a new approval. Newly added entries are disabled.

A tool call names its source server and presents its arguments for approval. Tool annotations are information from the server, not permission grants. Project YOLO mode also auto-approves MCP tool calls; leave it off when you want to review each call. Connection approval and requests for user input remain separate.

Resources and prompts have their own pickers in native chat. Resources are attached as context; selecting a prompt prepares content for you to review before sending. Unsupported content is reported, and assistant messages from a server prompt are not injected as trusted conversation history.

For HTTP servers that support it, enable OAuth and use **Sign in**. Blade opens the authorization page and stores tokens in the OS credential store. OAuth tokens are not forwarded to ACP agents. **Sign out** clears Blade's stored sign-in; it does not promise to revoke the grant at the provider.

### Bit Lantern

Bit Lantern is the new name of Atlas Scout. Add it as a stdio MCP server using your installed `bitlantern` executable and its `mcp` arguments. Use `bitlantern mcp --help` to check the workspace/cache options for your installed version. The launch review shows the working directory that Blade will use.

Existing user definitions are not rewritten automatically. If an old definition still runs an Atlas Scout executable, edit its name, executable and arguments to match the installed Bit Lantern, save, test and approve the changed launch. Keeping the same entry retains its stable identity and agent forwarding selections.

## Add and use an ACP agent

1. Install and sign in to the agent using its own supported setup. Blade does not install agents or supply their subscriptions.
2. In **Settings → MCP / ACP → ACP agents**, add the executable and separate arguments. Examples: `opencode` with argument `acp`, or Antigravity's `agy` with argument `acp`.
3. Add required environment variables or credential references. Enable and save the entry. Optionally select MCP servers to share with it.
4. From the agent button in the chat header, choose the agent. Review its executable, working directory, variables and shared MCP servers, then approve the launch.
5. If sign-in is required, use the method the agent offers. Terminal sign-in runs that agent's program in a Blade terminal and restarts it under the same approved configuration after success.
6. Use the agent's model, effort and mode controls where offered. These controls are disabled during a turn. Send a prompt, review permission requests, and use **Stop** to cancel or **End session** to close the agent.

Blade displays streamed replies, thoughts, plans and tool reports. A tool report describes what the agent did; Blade does not execute it again. Permission cards show the agent's exact choices. Requests for input require an explicit answer; review the full address before opening an external page.

Programs inherit a limited environment. If an agent's provider uses a shell variable such as an API key, add that variable explicitly as a credential reference in its environment settings.

Agents can use Blade's file and terminal callbacks. File writes through Blade remain reviewable and cannot overwrite unsaved editor edits or escape the workspace. Terminals show bounded output and exit status. An agent may instead use its own filesystem and command tools: launching a local program is a trust decision, not an OS sandbox.

One agent session is live at a time. Changing workspace, switching away from its conversation or ending the session stops it. Saved conversations remain readable with tool reports, plans, stop reasons and terminal snapshots. A snapshot can say **Running when saved**; it is not a live process monitor. Terminal history retains up to 16 terminals with the latest 64 KiB of output each per turn, with an omission notice if needed. Earlier conversations saved before terminal snapshots were supported contain only the terminal references.

Reconnect uses the agent's advertised resume or load capability. If the agent cannot continue its session, Blade clearly reports that a new one was started. Blade's displayed history only includes pages already loaded; use **Load older messages** to view earlier pages.

### MCP servers shared with an agent

Shared servers are started and called by the agent, separately from Blade's native MCP connections. The launch review identifies the servers and credential names being shared. Blade lists skipped servers with reasons.

Blade forwards enabled stdio servers whose working directory is the workspace, and HTTP servers when the agent advertises HTTP support. It does not forward OAuth tokens, disabled servers, stdio servers with a different working directory, plain HTTP to another host, or unsupported transports. An agent's own MCP behavior and permissions apply after forwarding.

Changing an active agent's approved command, credentials, workspace policy or forwarding configuration ends its session. Reconnect to review and approve the new configuration.

**Observed compatibility limit (2026-11-27):** Antigravity CLI 1.5.18 with Gemini 4 Neon completed conversations, images, permission-controlled file/terminal tasks and session resume. However, when sharing Bit Lantern 1.0.0-preview.30, Antigravity showed empty results for its structured-only MCP responses. This pair is not qualified for shared-server use. Blade's native Bit Lantern connection reads those results correctly. Sharing a server delegates its result handling to the agent; a successful connection alone does not establish compatibility.

## Disable integrations or Symbols Index

**Allow MCP servers** and **Allow ACP agents** are independent switches in Settings. Save to apply them across workspaces. Switching a protocol off blocks its connection tests and new launches and stops its active connections or sessions. Turning off MCP also ends agents whose approved forwarding changes. Definitions, stored credentials and conversation history are retained. Turning a switch back on restores eligibility; it does not itself approve a new launch.

**Symbols Index** has an independent machine default and workspace override in the same section. Turning it off cancels built-in indexing and removes index-dependent capabilities. File access, editing, terminals and file-based context continue to work. Bit Lantern or another MCP server can provide code intelligence without enabling Blade's index. Turning the index off does not automatically start an external server or delete its saved cache.

## Supported protocol surface

| Feature | Blade support |
|---|---|
| MCP stdio / Streamable HTTP | Supported; discovery for revision 2026-07-28 and legacy fallback to 2025-11-25 |
| MCP tools | Discovery, pagination, refresh/change notices, approved calls, cancellation and bounded results |
| MCP resources | Listing, templates and explicit reads; text/image attachments with size limits |
| MCP prompts | Listing, arguments and preview before sending |
| MCP HTTP authentication | Configured headers and OAuth; secrets in the OS credential store |
| MCP requests for input | Form and URL elicitation, including bounded multi-round requests |
| Native local / cloud chat | Local execution supported; cloud MCP requires the server's negotiated external-tool catalog and matching acknowledgement |
| ACP transport / version | Local stdio, stable ACP v1 |
| ACP conversations | Streaming, tool reports, plans, permissions, cancellation, history and capability-based reconnect |
| ACP callbacks | Workspace file read/write and supervised terminals |
| ACP session settings | Config options and legacy modes, where offered |
| ACP sign-in / user input | Agent methods, terminal sign-in, form and URL elicitation |
| ACP images | When advertised; up to 8 images and 8 MiB of prompt content |
| ACP MCP forwarding | stdio; HTTP when advertised, with the restrictions above |

This is Blade's implemented surface, not a promise that every agent or server exercises every feature. Protocol fixtures cover error paths and unsupported capabilities. Real-agent results and packaged-platform qualification are recorded separately during release validation.

Not supported: legacy standalone SSE MCP transport, MCP resource subscriptions, arbitrary MCP extensions or server-driven sampling, ACP v2, audio prompts, session fork/list/close/logout operations, or running these integrations through remote control. Request-scoped ACP elicitation before a session exists is declined. New optional capabilities are not silently enabled.

### Troubleshooting

- **Program not found:** use an absolute executable path if the desktop session's PATH differs from your terminal. Check arguments separately.
- **Disabled:** check the protocol switch, entry enablement and workspace override, then save.
- **Configuration changed / approval expired:** review and approve a fresh launch. Approvals are single use and tied to their workspace and configuration.
- **Secret unavailable:** unlock the OS credential store; do not replace a secret with a blank value.
- **Cloud server did not acknowledge MCP:** use a compatible daemon deployment or native local chat. Blade does not send external calls through an unacknowledged catalog.
- **Agent needs authentication:** sign in through its offered method or its own CLI, then reconnect. An installed program is not necessarily an authenticated agent.
- **Agent process exited / no response:** test the exact executable and arguments, inspect its own diagnostics, then reconnect. Blade does not automatically replay a failed tool call.

Protocol references: [MCP specification](https://modelcontextprotocol.io/specification/2026-07-28), [ACP v1](https://agentclientprotocol.com/protocol/v1/overview), [Antigravity ACP setup](https://antigravity.google/docs/cli/acp/), [OpenCode ACP setup](https://opencode.ai/docs/cli/acp/).
