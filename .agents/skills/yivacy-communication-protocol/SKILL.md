---
name: yivacy-communication-protocol
description: Use when inspecting, changing, or documenting Yivacy's engine, candidate-window, or WebView/Rust communication protocols.
---

# Yivacy Communication Protocol

Use this skill for work on messages exchanged by the engine server, TSF bridge, candidate window, and settings UI. Treat the Rust IPC types and channel handlers as the contract source. Keep payload examples in the JSON collection; the Markdown overview describes framing, ordering, and behavior.

- Read [protocol overview and examples](references/protocol-examples.md) for framing, channel behavior, message ordering, and sample payloads.
- Read the [machine-readable example collection](references/protocol-examples.json) when exact payloads are needed for tools or documentation.

## Contract locations

- Engine messages: `packages/shared/ipc/src/engine.rs`
- Candidate messages: `packages/shared/ipc/src/candidate.rs`
- UI/engine wrappers: `packages/shared/ipc/src/ui.rs`
- Framing and named-pipe transport: `packages/shared/winpipe/src/lib.rs`
- Engine session ownership and routing: `packages/server/src/engine_host/`
- Candidate routing: `packages/ui/src-tauri/src/candidate_pipe.rs`
- WebView candidate commands and events: `packages/ui/src-tauri/src/candidate_window.rs`
- WebView settings commands: `packages/ui/src-tauri/src/settings/commands.rs`, `settings/dictionaries.rs`, and `settings/octagram.rs`
- Tauri command registration: `packages/ui/src-tauri/src/main.rs`

## Current protocol invariants

- Both named pipes carry a four-byte big-endian payload length followed by UTF-8 JSON; the maximum payload is 65,536 bytes.
- The engine server has one active session globally. A successful `attach` transfers ownership to that connection; requests from the previous owner are rejected. Engine `revision` values reject input based on an outdated engine view.
- The candidate channel routes actions and viewport updates to the connection that published the current snapshot. Named-pipe revisions belong to each TSF instance. The UI assigns a unique display revision across all connections, maps navigation intents to that display revision, and translates accepted WebView actions and viewports back to the owner's TSF revision.
- Each navigation intent has a per-snapshot `navigation_id`; a viewport echoes the last applied id (zero for the initial page). TSF buffers subsequent host keys until the matching revision/id report arrives. Boundary-clamped moves must also be acknowledged.
- The Tauri WebView/Rust interface has its own command and event payloads. It is distinct from the JSON envelopes carried over named pipes.
- Communication messages and endpoints do not carry compatibility version numbers. Ship the server, bridge, and UI together when changing message shapes. Candidate snapshots include a `selectable` flag, and engine session views include `candidates_selectable`. When changing message shapes or transport behavior, update the source contract and JSON examples together, and revise the overview when behavior changes. Keep examples representative of encoder output; use existing serialization/round-trip coverage when validation is requested.
- TSF edits update the engine pre-edit through `Edit` while retaining the previous candidate list as nonselectable. Candidate refresh runs in the background for the latest engine revision; stale completions are rejected by both UI routing and TSF. A sideband interrupt cancels an in-flight refresh when the key's actual mapping performs an edit that invalidates that refresh.
