# apple-reminder-mcp

A clean, concise MCP (Model Context Protocol) server for **Apple Reminders** on macOS, written in Rust using the official [`rmcp`](https://crates.io/crates/rmcp) SDK and native macOS **EventKit** ([`objc2-event-kit`](https://crates.io/crates/objc2-event-kit)).

## Features

- **Native EventKit**: Direct macOS framework integration — fast, typed, and does not require Reminders.app to be open.
- **Embedded `Info.plist`**: `build.rs` embeds `NSRemindersFullAccessUsageDescription` into the Mach-O binary so macOS TCC prompts work natively.
- **Full CRUD** for both reminder lists and reminders over MCP `stdio` transport.

## Tools

| Tool | Description |
| --- | --- |
| `list_lists` | List all reminder lists (ID, title, account source, default status) |
| `create_list` | Create a new reminder list |
| `delete_list` | Delete a non-default reminder list by its immutable ID |
| `list_reminders` | List/search reminders with filters (`list`, `status`, `search`, `priority`, `due_after`, `due_before`, `limit`) |
| `get_reminder` | Fetch a single reminder by ID |
| `create_reminder` | Create a reminder (`title`, `list`, `notes`, `due_date`, `priority`, `url`) |
| `update_reminder` | Update any field of an existing reminder, move between lists, or clear due date |
| `complete_reminder` | Mark a reminder completed or incomplete |
| `delete_reminder` | Permanently delete a reminder by ID |

## Build

Requires macOS and Rust (`cargo`).

```bash
cargo build --release
```

The binary is built at `target/release/apple-reminder-mcp`.

## Permissions

On first tool call, macOS will prompt for Reminders access. If denied, grant access in:

**System Settings → Privacy & Security → Reminders**

(When launched by an MCP host such as Claude Desktop, Cursor, or Terminal/Copilot CLI, macOS may attribute the permission to the host app.)

## MCP Client Configuration

```json
{
  "mcpServers": {
    "apple-reminders": {
      "command": "/Users/bat3man/Desktop/Workarea/apple-reminder-mcp/target/release/apple-reminder-mcp"
    }
  }
}
```

### Optional Delete Confirmation (HITL)

Pass `--confirm-delete` to require explicit human-in-the-loop confirmation via MCP elicitation before `delete_reminder` or `delete_list` executes (works even when the client is in auto-approve/YOLO mode):

```json
{
  "mcpServers": {
    "apple-reminders": {
      "command": "/Users/bat3man/Desktop/Workarea/apple-reminder-mcp/target/release/apple-reminder-mcp",
      "args": ["--confirm-delete"]
    }
  }
}
```
