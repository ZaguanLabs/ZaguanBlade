# Protocol compatibility fixtures

Run from the repository root:

```sh
bun run test:protocols
```

This standalone test crate checks `rmcp = 3.13.0` and
`agent-client-protocol = 5.9.0`, matching Blade's application SDK versions.
Its independent lockfile makes the checks reproducible. ACP's unstable v2
feature is disabled; SDK version 5.9.0 is tested with stable wire protocol v1.

Raw JSON peers exercise MCP discovery for 2026-07-28, automatic fallback to
2025-11-25 after rejected discovery, tool discovery and structured tool results.
The ACP fixture creates a session, sends a prompt, declines a permission request,
and receives a message update before prompt completion. Each conversation has a
ten-second timeout and runs over in-memory byte streams without model accounts.

These fixtures check SDK wire interoperability. They do not qualify
subprocess supervision, packaged executable lookup, Streamable HTTP, OAuth, MCP
elicitation, real Bit Lantern workspace selection, or real ACP agents. The
broader child-process, HTTP, authentication and elicitation feature sets are
enabled here to check compilation separately from the application's narrower
SDK feature sets.

## Opt-in installed-program qualification

The application's ignored tests use its actual supervisor and protocol actors:

```sh
ZBLADE_BIT_LANTERN_BINARY=/absolute/path/to/bitlantern \
  cargo test --manifest-path src-tauri/Cargo.toml --lib \
  bit_lantern_live_workspace_smoke -- --ignored --nocapture

ZBLADE_ACP_BINARY=/absolute/path/to/agy \
  cargo test --manifest-path src-tauri/Cargo.toml --lib \
  installed_agent_live_qualification -- --ignored --nocapture
```

The ACP test defaults to argument `acp`; override `ZBLADE_ACP_ARGS` with a JSON
array. It uses the agent's existing sign-in and may consume model credits. It
creates a temporary workspace, negotiates capabilities, reapplies a reported
session setting, checks a streamed marker reply, records the turn and reconnects.
It does not perform interactive sign-in for you.

If the agent's provider needs a shell credential, explicitly select its variable
name with `ZBLADE_ACP_ENV_NAMES` (comma-separated names). The harness resolves only
those variables through temporary secret references; it does not log their values
or alter the OS credential store. Normal Blade setup requires configuring the same
credential references in the agent's environment settings.
`ZBLADE_ACP_MODEL` selects an advertised model value for the temporary session,
without editing the agent's saved default model.

For an explicitly chosen tool task, set `ZBLADE_ACP_PROMPT` and the reply marker
`ZBLADE_ACP_EXPECT` (default `BLADE_ACP_OK`). Permissions are cancelled by default;
`ZBLADE_ACP_ALLOW_ONCE=1` selects only an offered `allow_once` option. Supplying
`ZBLADE_BIT_LANTERN_BINARY` also shares a Bit Lantern server rooted in the temporary
fixture workspace. Agent-reported tools and callbacks are counted separately:
a successful reply alone does not prove that an agent used Blade's callbacks.
`ZBLADE_ACP_IMAGE=1` attaches a one-pixel PNG when testing an image-capable agent.
`ZBLADE_ACP_EXPECT_FILE` checks the exact trimmed content of `fixture.txt` after a
tool task. These tests do not replace the packaged application's UI and platform checks.
