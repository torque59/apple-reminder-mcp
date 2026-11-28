use std::collections::BTreeMap;

use rmcp::{
    elicit_safe,
    handler::server::{tool::InputResponses, wrapper::Parameters},
    model::{
        CallToolResponse, CallToolResult, ContentBlock, ElicitRequest, ElicitRequestParams,
        ElicitResult, ElicitationAction, ElicitationSchema, InputRequest, InputRequiredResult,
        ProtocolVersion,
    },
    service::{ElicitationError, RequestContext, RoleServer},
    tool, tool_handler, tool_router, ErrorData as McpError, ServerHandler,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::eventkit::EventKitClient;
use crate::models::{
    parse_due_date, parse_filter_datetime, CompletionFilter, CreateReminderInput, Priority,
    ReminderFilter, UpdateReminderInput,
};

#[derive(Clone)]
pub struct AppleRemindersServer {
    client: EventKitClient,
    confirm_delete: bool,
}

impl AppleRemindersServer {
    pub fn new(confirm_delete: bool) -> Self {
        Self {
            client: EventKitClient::new(),
            confirm_delete,
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CreateListArgs {
    /// Name of the new reminder list.
    pub title: String,
    /// Optional account/source name (e.g. "iCloud"). Defaults to the default reminders account.
    pub source: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeleteListArgs {
    /// Immutable reminder list ID (`id` from `list_lists`) to delete.
    pub id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListRemindersArgs {
    /// Filter by reminder list name or ID.
    pub list: Option<String>,
    /// Filter by completion status: "incomplete" (default), "completed", or "all".
    pub status: Option<CompletionFilter>,
    /// Case-insensitive substring search in title and notes.
    pub search: Option<String>,
    /// Filter by priority: "none", "low", "medium", or "high".
    pub priority: Option<Priority>,
    /// Include reminders due on or after this date (YYYY-MM-DD or RFC 3339).
    pub due_after: Option<String>,
    /// Include reminders due on or before this date (YYYY-MM-DD or RFC 3339).
    pub due_before: Option<String>,
    /// Maximum number of reminders to return.
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReminderIdArgs {
    /// Reminder identifier (`id`).
    pub id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CreateReminderArgs {
    /// Title of the reminder.
    pub title: String,
    /// Target reminder list name or ID. Defaults to the default Reminders list.
    pub list: Option<String>,
    /// Optional notes body.
    pub notes: Option<String>,
    /// Optional due date: "YYYY-MM-DD", "YYYY-MM-DD HH:MM", or RFC 3339 (e.g. "2026-12-01T14:30:00Z").
    pub due_date: Option<String>,
    /// Optional priority: "none", "low", "medium", or "high".
    pub priority: Option<Priority>,
    /// Optional URL to attach to the reminder.
    pub url: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct UpdateReminderArgs {
    /// Reminder identifier (`id`) to update.
    pub id: String,
    /// New title.
    pub title: Option<String>,
    /// Move reminder to another list (by name or ID).
    pub list: Option<String>,
    /// New notes (pass empty string "" to clear).
    pub notes: Option<String>,
    /// New due date ("YYYY-MM-DD", "YYYY-MM-DD HH:MM", or RFC 3339).
    pub due_date: Option<String>,
    /// Set to true to remove the existing due date.
    pub clear_due_date: Option<bool>,
    /// New priority: "none", "low", "medium", or "high".
    pub priority: Option<Priority>,
    /// Mark reminder completed (true) or incomplete (false).
    pub completed: Option<bool>,
    /// New URL (pass empty string "" to clear).
    pub url: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CompleteReminderArgs {
    /// Reminder identifier (`id`).
    pub id: String,
    /// Completion state (defaults to true).
    pub completed: Option<bool>,
}

const CONFIRM_DELETE_KEY: &str = "confirm_delete";

#[derive(Debug, Deserialize, JsonSchema)]
struct DeleteConfirmation {
    /// Set to true to confirm permanent deletion.
    confirm: bool,
}

elicit_safe!(DeleteConfirmation);

enum ConfirmOutcome {
    Confirmed,
    Cancelled,
    NeedsInput(InputRequiredResult),
}

async fn confirm_delete(
    ctx: &RequestContext<RoleServer>,
    input_responses: Option<rmcp::model::InputResponses>,
    prompt: String,
) -> Result<ConfirmOutcome, McpError> {
    if let Some(raw) = input_responses.and_then(|mut m| m.remove(CONFIRM_DELETE_KEY)) {
        let elicit_res: ElicitResult = serde_json::from_value(raw).map_err(|e| {
            McpError::invalid_params(format!("Invalid elicitation response: {e}"), None)
        })?;
        return match elicit_res.action {
            ElicitationAction::Accept => {
                let confirmed = elicit_res
                    .content
                    .and_then(|v| serde_json::from_value::<DeleteConfirmation>(v).ok())
                    .is_some_and(|c| c.confirm);
                Ok(if confirmed {
                    ConfirmOutcome::Confirmed
                } else {
                    ConfirmOutcome::Cancelled
                })
            }
            ElicitationAction::Decline | ElicitationAction::Cancel | _ => {
                Ok(ConfirmOutcome::Cancelled)
            }
        };
    }

    let use_mrtr = ctx
        .protocol_version()
        .is_some_and(|v| v.as_str() >= ProtocolVersion::V_2026_07_28.as_str());

    if use_mrtr {
        let schema = ElicitationSchema::from_type::<DeleteConfirmation>().map_err(|e| {
            McpError::internal_error(format!("Failed to build confirmation schema: {e}"), None)
        })?;
        let req = ElicitRequest::new(ElicitRequestParams::FormElicitationParams {
            meta: None,
            message: prompt,
            requested_schema: schema,
        });
        let mut requests = BTreeMap::new();
        requests.insert(CONFIRM_DELETE_KEY.to_string(), InputRequest::Elicitation(req));
        return Ok(ConfirmOutcome::NeedsInput(
            InputRequiredResult::from_input_requests(requests),
        ));
    }

    match ctx.peer.elicit::<DeleteConfirmation>(prompt).await {
        Ok(Some(res)) if res.confirm => Ok(ConfirmOutcome::Confirmed),
        Ok(_) | Err(ElicitationError::UserDeclined | ElicitationError::UserCancelled) => {
            Ok(ConfirmOutcome::Cancelled)
        }
        Err(ElicitationError::CapabilityNotSupported) => Err(McpError::internal_error(
            "Deletion requires human confirmation via MCP elicitation, which this client does not support.",
            None,
        )),
        Err(e) => Err(McpError::internal_error(
            format!("Deletion confirmation failed: {e}"),
            None,
        )),
    }
}

fn json_result<T: Serialize>(value: &T) -> Result<CallToolResult, McpError> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|e| McpError::internal_error(format!("Serialization error: {e}"), None))?;
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

fn map_err(err: anyhow::Error) -> McpError {
    McpError::internal_error(err.to_string(), None)
}

#[tool_router]
impl AppleRemindersServer {
    #[tool(
        description = "List all Apple Reminders lists with their IDs, titles, sources, and default status.",
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    async fn list_lists(&self) -> Result<CallToolResult, McpError> {
        let lists = self.client.list_lists().await.map_err(map_err)?;
        json_result(&lists)
    }

    #[tool(
        description = "Create a new Apple Reminders list.",
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn create_list(
        &self,
        Parameters(args): Parameters<CreateListArgs>,
    ) -> Result<CallToolResult, McpError> {
        let list = self
            .client
            .create_list(args.title, args.source)
            .await
            .map_err(map_err)?;
        json_result(&list)
    }

    #[tool(
        description = "Permanently delete a non-default Apple Reminders list by its immutable ID (and all reminders inside it).",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    async fn delete_list(
        &self,
        ctx: RequestContext<RoleServer>,
        InputResponses(input_responses): InputResponses,
        Parameters(args): Parameters<DeleteListArgs>,
    ) -> Result<CallToolResponse, McpError> {
        if self.confirm_delete {
            let lists = self.client.list_lists().await.map_err(map_err)?;
            let target = lists
                .iter()
                .find(|l| l.id == args.id)
                .ok_or_else(|| McpError::invalid_params(format!("Reminder list '{}' not found", args.id), None))?;

            let prompt = format!(
                "Permanently delete reminder list \"{}\" (id: {}) and all reminders inside it?",
                target.title, target.id
            );
            match confirm_delete(&ctx, input_responses, prompt).await? {
                ConfirmOutcome::NeedsInput(input_req) => return Ok(input_req.into()),
                ConfirmOutcome::Cancelled => {
                    return Ok(json_result(&serde_json::json!({ "deleted": false, "cancelled": true }))?.into());
                }
                ConfirmOutcome::Confirmed => {}
            }
        }

        self.client.delete_list(args.id).await.map_err(map_err)?;
        Ok(json_result(&serde_json::json!({ "deleted": true }))?.into())
    }

    #[tool(
        description = "List and search Apple Reminders with optional filters for list, completion status, text search, priority, due date range, and limit.",
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    async fn list_reminders(
        &self,
        Parameters(args): Parameters<ListRemindersArgs>,
    ) -> Result<CallToolResult, McpError> {
        let due_after = args
            .due_after
            .as_deref()
            .map(|s| parse_filter_datetime(s, false))
            .transpose()
            .map_err(|e| McpError::invalid_params(e.to_string(), None))?;
        let due_before = args
            .due_before
            .as_deref()
            .map(|s| parse_filter_datetime(s, true))
            .transpose()
            .map_err(|e| McpError::invalid_params(e.to_string(), None))?;

        let filter = ReminderFilter {
            list: args.list,
            status: args.status.unwrap_or_default(),
            search: args.search,
            priority: args.priority,
            due_after,
            due_before,
            limit: args.limit,
        };

        let reminders = self.client.list_reminders(filter).await.map_err(map_err)?;
        json_result(&reminders)
    }

    #[tool(
        description = "Get a single Apple Reminder by its ID.",
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    async fn get_reminder(
        &self,
        Parameters(args): Parameters<ReminderIdArgs>,
    ) -> Result<CallToolResult, McpError> {
        let reminder = self.client.get_reminder(args.id).await.map_err(map_err)?;
        json_result(&reminder)
    }

    #[tool(
        description = "Create a new Apple Reminder with optional list, notes, due date, priority, and HTTP(S) URL.",
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn create_reminder(
        &self,
        Parameters(args): Parameters<CreateReminderArgs>,
    ) -> Result<CallToolResult, McpError> {
        let due_date = args
            .due_date
            .as_deref()
            .map(parse_due_date)
            .transpose()
            .map_err(|e| McpError::invalid_params(e.to_string(), None))?;

        let input = CreateReminderInput {
            title: args.title,
            list: args.list,
            notes: args.notes,
            due_date,
            priority: args.priority,
            url: args.url,
        };

        let reminder = self.client.create_reminder(input).await.map_err(map_err)?;
        json_result(&reminder)
    }

    #[tool(
        description = "Update an existing Apple Reminder (title, list, notes, due date, priority, completion status, or HTTP(S) URL).",
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    async fn update_reminder(
        &self,
        Parameters(args): Parameters<UpdateReminderArgs>,
    ) -> Result<CallToolResult, McpError> {
        let due_date = args
            .due_date
            .as_deref()
            .map(parse_due_date)
            .transpose()
            .map_err(|e| McpError::invalid_params(e.to_string(), None))?;

        let input = UpdateReminderInput {
            id: args.id,
            title: args.title,
            list: args.list,
            notes: args.notes,
            due_date,
            clear_due_date: args.clear_due_date.unwrap_or(false),
            priority: args.priority,
            completed: args.completed,
            url: args.url,
        };

        let reminder = self.client.update_reminder(input).await.map_err(map_err)?;
        json_result(&reminder)
    }

    #[tool(
        description = "Mark an Apple Reminder as completed or incomplete.",
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    async fn complete_reminder(
        &self,
        Parameters(args): Parameters<CompleteReminderArgs>,
    ) -> Result<CallToolResult, McpError> {
        let input = UpdateReminderInput {
            id: args.id,
            completed: Some(args.completed.unwrap_or(true)),
            ..Default::default()
        };

        let reminder = self.client.update_reminder(input).await.map_err(map_err)?;
        json_result(&reminder)
    }

    #[tool(
        description = "Permanently delete an Apple Reminder by its ID.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    async fn delete_reminder(
        &self,
        ctx: RequestContext<RoleServer>,
        InputResponses(input_responses): InputResponses,
        Parameters(args): Parameters<ReminderIdArgs>,
    ) -> Result<CallToolResponse, McpError> {
        if self.confirm_delete {
            let reminder = self
                .client
                .get_reminder(args.id.clone())
                .await
                .map_err(map_err)?;
            let prompt = format!(
                "Permanently delete reminder \"{}\" from list \"{}\"?",
                reminder.title, reminder.list_title
            );
            match confirm_delete(&ctx, input_responses, prompt).await? {
                ConfirmOutcome::NeedsInput(input_req) => return Ok(input_req.into()),
                ConfirmOutcome::Cancelled => {
                    return Ok(json_result(&serde_json::json!({ "deleted": false, "cancelled": true }))?.into());
                }
                ConfirmOutcome::Confirmed => {}
            }
        }

        self.client
            .delete_reminder(args.id)
            .await
            .map_err(map_err)?;
        Ok(json_result(&serde_json::json!({ "deleted": true }))?.into())
    }
}

#[tool_handler(
    name = "apple-reminder-mcp",
    version = "0.1.0",
    instructions = "Manage Apple Reminders and reminder lists on macOS via native EventKit. Use list_lists to discover lists, list_reminders to search/filter tasks, and create/update/complete/delete tools to manage reminders."
)]
impl ServerHandler for AppleRemindersServer {}
