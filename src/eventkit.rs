#[cfg(not(target_os = "macos"))]
compile_error!("apple-reminder-mcp requires macOS (EventKit framework).");

use std::sync::mpsc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use block2::RcBlock;
use chrono::{DateTime, Local, Utc};
use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2_event_kit::{
    EKAuthorizationStatus, EKCalendar, EKEntityType, EKEventStore, EKReminder, EKSourceType,
};
use objc2_foundation::{
    NSArray, NSCalendar, NSDate, NSDateComponentUndefined, NSDateComponents, NSError, NSString,
    NSURL,
};
use tokio::sync::oneshot;

use crate::models::{
    validate_reminder_url, CompletionFilter, CreateReminderInput, ParsedDueDate, Priority,
    Reminder, ReminderFilter, ReminderList, UpdateReminderInput,
};

enum Command {
    ListLists(oneshot::Sender<Result<Vec<ReminderList>>>),
    CreateList {
        title: String,
        source: Option<String>,
        reply: oneshot::Sender<Result<ReminderList>>,
    },
    DeleteList {
        list: String,
        reply: oneshot::Sender<Result<()>>,
    },
    ListReminders {
        filter: ReminderFilter,
        reply: oneshot::Sender<Result<Vec<Reminder>>>,
    },
    GetReminder {
        id: String,
        reply: oneshot::Sender<Result<Reminder>>,
    },
    CreateReminder {
        input: CreateReminderInput,
        reply: oneshot::Sender<Result<Reminder>>,
    },
    UpdateReminder {
        input: UpdateReminderInput,
        reply: oneshot::Sender<Result<Reminder>>,
    },
    DeleteReminder {
        id: String,
        reply: oneshot::Sender<Result<()>>,
    },
}

/// Thread-safe handle to a single dedicated EventKit worker thread.
#[derive(Clone)]
pub struct EventKitClient {
    tx: mpsc::Sender<Command>,
}

impl EventKitClient {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<Command>();
        std::thread::Builder::new()
            .name("eventkit-worker".into())
            .spawn(move || worker_loop(rx))
            .expect("failed to spawn EventKit worker thread");
        Self { tx }
    }

    async fn call<T>(&self, build: impl FnOnce(oneshot::Sender<Result<T>>) -> Command) -> Result<T> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(build(reply_tx))
            .map_err(|_| anyhow!("EventKit worker thread exited unexpectedly"))?;
        reply_rx
            .await
            .map_err(|_| anyhow!("EventKit worker dropped reply channel"))?
    }

    pub async fn list_lists(&self) -> Result<Vec<ReminderList>> {
        self.call(Command::ListLists).await
    }

    pub async fn create_list(&self, title: String, source: Option<String>) -> Result<ReminderList> {
        self.call(|reply| Command::CreateList {
            title,
            source,
            reply,
        })
        .await
    }

    pub async fn delete_list(&self, list: String) -> Result<()> {
        self.call(|reply| Command::DeleteList { list, reply }).await
    }

    pub async fn list_reminders(&self, filter: ReminderFilter) -> Result<Vec<Reminder>> {
        self.call(|reply| Command::ListReminders { filter, reply })
            .await
    }

    pub async fn get_reminder(&self, id: String) -> Result<Reminder> {
        self.call(|reply| Command::GetReminder { id, reply }).await
    }

    pub async fn create_reminder(&self, input: CreateReminderInput) -> Result<Reminder> {
        self.call(|reply| Command::CreateReminder { input, reply })
            .await
    }

    pub async fn update_reminder(&self, input: UpdateReminderInput) -> Result<Reminder> {
        self.call(|reply| Command::UpdateReminder { input, reply })
            .await
    }

    pub async fn delete_reminder(&self, id: String) -> Result<()> {
        self.call(|reply| Command::DeleteReminder { id, reply })
            .await
    }
}

fn worker_loop(rx: mpsc::Receiver<Command>) {
    let store = unsafe { EKEventStore::new() };
    let mut authorized = false;

    while let Ok(cmd) = rx.recv() {
        if !authorized {
            match ensure_access(&store) {
                Ok(()) => authorized = true,
                Err(e) => {
                    reply_err(cmd, e);
                    continue;
                }
            }
        }

        match cmd {
            Command::ListLists(reply) => {
                let _ = reply.send(handle_list_lists(&store));
            }
            Command::CreateList {
                title,
                source,
                reply,
            } => {
                let _ = reply.send(handle_create_list(&store, &title, source.as_deref()));
            }
            Command::DeleteList { list, reply } => {
                let _ = reply.send(handle_delete_list(&store, &list));
            }
            Command::ListReminders { filter, reply } => {
                let _ = reply.send(handle_list_reminders(&store, &filter));
            }
            Command::GetReminder { id, reply } => {
                let _ = reply.send(handle_get_reminder(&store, &id));
            }
            Command::CreateReminder { input, reply } => {
                let _ = reply.send(handle_create_reminder(&store, &input));
            }
            Command::UpdateReminder { input, reply } => {
                let _ = reply.send(handle_update_reminder(&store, &input));
            }
            Command::DeleteReminder { id, reply } => {
                let _ = reply.send(handle_delete_reminder(&store, &id));
            }
        }
    }
}

fn reply_err(cmd: Command, err: anyhow::Error) {
    match cmd {
        Command::ListLists(r) => {
            let _ = r.send(Err(err));
        }
        Command::CreateList { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        Command::DeleteList { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        Command::ListReminders { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        Command::GetReminder { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        Command::CreateReminder { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        Command::UpdateReminder { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        Command::DeleteReminder { reply, .. } => {
            let _ = reply.send(Err(err));
        }
    }
}

fn ensure_access(store: &EKEventStore) -> Result<()> {
    let status = unsafe { EKEventStore::authorizationStatusForEntityType(EKEntityType::Reminder) };

    if status == EKAuthorizationStatus::FullAccess {
        return Ok(());
    }

    if status == EKAuthorizationStatus::Denied || status == EKAuthorizationStatus::Restricted {
        bail!(
            "Apple Reminders access is denied or restricted. Grant permission in System Settings -> Privacy & Security -> Reminders."
        );
    }

    let (tx, rx) = mpsc::channel::<Result<bool>>();
    let block = RcBlock::new(move |granted: Bool, error: *mut NSError| {
        let res = if !error.is_null() {
            let err = unsafe { &*error };
            Err(anyhow!("EventKit authorization error: {}", err.localizedDescription()))
        } else {
            Ok(granted.as_bool())
        };
        let _ = tx.send(res);
    });

    unsafe {
        store.requestFullAccessToRemindersWithCompletion(RcBlock::as_ptr(&block));
    }

    let granted = rx
        .recv_timeout(Duration::from_secs(60))
        .context("Timed out waiting for macOS Reminders permission prompt")??;

    if !granted {
        bail!(
            "Apple Reminders permission was not granted. Enable access in System Settings -> Privacy & Security -> Reminders."
        );
    }

    Ok(())
}

fn handle_list_lists(store: &EKEventStore) -> Result<Vec<ReminderList>> {
    unsafe {
        let default_id = store
            .defaultCalendarForNewReminders()
            .map(|c| c.calendarIdentifier().to_string());
        let calendars = store.calendarsForEntityType(EKEntityType::Reminder);
        let mut out = Vec::with_capacity(calendars.count());
        for cal in calendars.iter() {
            out.push(calendar_to_model(&cal, default_id.as_deref()));
        }
        Ok(out)
    }
}

fn handle_create_list(
    store: &EKEventStore,
    title: &str,
    source_name: Option<&str>,
) -> Result<ReminderList> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        bail!("List title cannot be empty");
    }

    unsafe {
        let calendar = EKCalendar::calendarForEntityType_eventStore(EKEntityType::Reminder, store);
        calendar.setTitle(&NSString::from_str(trimmed));

        let source = if let Some(name) = source_name {
            let sources = store.sources();
            sources
                .iter()
                .find(|s| s.title().to_string().eq_ignore_ascii_case(name))
                .ok_or_else(|| anyhow!("Reminders source '{name}' not found"))?
        } else if let Some(default_cal) = store.defaultCalendarForNewReminders() {
            default_cal
                .source()
                .ok_or_else(|| anyhow!("Default reminders list has no source"))?
        } else {
            let sources = store.sources();
            sources
                .iter()
                .find(|s| {
                    matches!(
                        s.sourceType(),
                        EKSourceType::CalDAV | EKSourceType::Local | EKSourceType::Exchange
                    )
                })
                .ok_or_else(|| anyhow!("No writable Reminders account source found"))?
        };

        calendar.setSource(Some(&source));
        store
            .saveCalendar_commit_error(&calendar, true)
            .map_err(|e| anyhow!("Failed to create reminder list: {}", e.localizedDescription()))?;

        let default_id = store
            .defaultCalendarForNewReminders()
            .map(|c| c.calendarIdentifier().to_string());
        Ok(calendar_to_model(&calendar, default_id.as_deref()))
    }
}

fn handle_delete_list(store: &EKEventStore, list_id: &str) -> Result<()> {
    unsafe {
        let calendars = store.calendarsForEntityType(EKEntityType::Reminder);
        let calendar = calendars
            .iter()
            .find(|c| c.calendarIdentifier().to_string() == list_id)
            .ok_or_else(|| {
                anyhow!("Reminder list with ID '{list_id}' not found (use list_lists to get exact ID)")
            })?;

        if let Some(default_cal) = store.defaultCalendarForNewReminders() {
            if default_cal.calendarIdentifier().to_string() == list_id {
                bail!("Refusing to delete the default Reminders list '{}'", calendar.title());
            }
        }

        if !calendar.allowsContentModifications() {
            bail!("Reminder list '{}' does not allow modifications", calendar.title());
        }
        store
            .removeCalendar_commit_error(&calendar, true)
            .map_err(|e| anyhow!("Failed to delete reminder list: {}", e.localizedDescription()))?;
        Ok(())
    }
}

fn handle_list_reminders(store: &EKEventStore, filter: &ReminderFilter) -> Result<Vec<Reminder>> {
    unsafe {
        let calendars_opt = if let Some(ref list_ref) = filter.list {
            let cal = find_calendar(store, list_ref)?;
            Some(NSArray::from_retained_slice(&[cal]))
        } else {
            None
        };

        let predicate = store.predicateForRemindersInCalendars(calendars_opt.as_deref());
        let (tx, rx) = mpsc::channel::<Vec<(Reminder, Option<DateTime<Utc>>)>>();

        let block = RcBlock::new(move |reminders_ptr: *mut NSArray<EKReminder>| {
            let mut items = Vec::new();
            if !reminders_ptr.is_null() {
                let arr = &*reminders_ptr;
                items.reserve(arr.count());
                for rem in arr.iter() {
                    let due_utc = reminder_due_utc(&rem);
                    items.push((reminder_to_model(&rem), due_utc));
                }
            }
            let _ = tx.send(items);
        });

        let token = store.fetchRemindersMatchingPredicate_completion(&predicate, &block);
        let fetched = match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(items) => items,
            Err(err) => {
                store.cancelFetchRequest(&token);
                return Err(err).context("Timed out fetching reminders from EventKit");
            }
        };

        let search_lower = filter.search.as_deref().map(|s| s.to_lowercase());
        let mut results: Vec<Reminder> = fetched
            .into_iter()
            .filter(|(r, due_utc)| {
                match filter.status {
                    CompletionFilter::Incomplete if r.completed => return false,
                    CompletionFilter::Completed if !r.completed => return false,
                    _ => {}
                }

                if let Some(p) = filter.priority {
                    if r.priority != p {
                        return false;
                    }
                }

                if let Some(ref q) = search_lower {
                    let in_title = r.title.to_lowercase().contains(q);
                    let in_notes = r
                        .notes
                        .as_deref()
                        .is_some_and(|n| n.to_lowercase().contains(q));
                    if !in_title && !in_notes {
                        return false;
                    }
                }

                if let Some(after) = filter.due_after {
                    match due_utc {
                        Some(dt) if *dt >= after => {}
                        _ => return false,
                    }
                }

                if let Some(before) = filter.due_before {
                    match due_utc {
                        Some(dt) if *dt <= before => {}
                        _ => return false,
                    }
                }

                true
            })
            .map(|(r, _)| r)
            .collect();

        if let Some(limit) = filter.limit {
            results.truncate(limit);
        }

        Ok(results)
    }
}

fn handle_get_reminder(store: &EKEventStore, id: &str) -> Result<Reminder> {
    unsafe {
        let reminder = find_reminder(store, id)?;
        Ok(reminder_to_model(&reminder))
    }
}

fn handle_create_reminder(store: &EKEventStore, input: &CreateReminderInput) -> Result<Reminder> {
    let title = input.title.trim();
    if title.is_empty() {
        bail!("Reminder title cannot be empty");
    }

    unsafe {
        let calendar = if let Some(ref list_ref) = input.list {
            find_calendar(store, list_ref)?
        } else {
            store
                .defaultCalendarForNewReminders()
                .ok_or_else(|| anyhow!("No default Reminders list configured"))?
        };

        let reminder = EKReminder::reminderWithEventStore(store);
        reminder.setCalendar(Some(&calendar));
        reminder.setTitle(Some(&NSString::from_str(title)));

        if let Some(ref notes) = input.notes {
            reminder.setNotes(Some(&NSString::from_str(notes)));
        }
        if let Some(priority) = input.priority {
            reminder.setPriority(priority.to_ek());
        }
        if let Some(due) = input.due_date {
            let comps = parsed_due_to_components(due);
            reminder.setDueDateComponents(Some(&comps));
        }
        if let Some(ref url_str) = input.url {
            let valid = validate_reminder_url(url_str)?;
            let url = NSURL::URLWithString(&NSString::from_str(valid))
                .ok_or_else(|| anyhow!("Invalid URL '{valid}'"))?;
            reminder.setURL(Some(&url));
        }

        store
            .saveReminder_commit_error(&reminder, true)
            .map_err(|e| anyhow!("Failed to save reminder: {}", e.localizedDescription()))?;

        Ok(reminder_to_model(&reminder))
    }
}

fn handle_update_reminder(store: &EKEventStore, input: &UpdateReminderInput) -> Result<Reminder> {
    unsafe {
        let reminder = find_reminder(store, &input.id)?;

        if let Some(ref title) = input.title {
            let trimmed = title.trim();
            if trimmed.is_empty() {
                bail!("Reminder title cannot be empty");
            }
            reminder.setTitle(Some(&NSString::from_str(trimmed)));
        }

        if let Some(ref list_ref) = input.list {
            let calendar = find_calendar(store, list_ref)?;
            reminder.setCalendar(Some(&calendar));
        }

        if let Some(ref notes) = input.notes {
            if notes.is_empty() {
                reminder.setNotes(None);
            } else {
                reminder.setNotes(Some(&NSString::from_str(notes)));
            }
        }

        if input.clear_due_date {
            reminder.setDueDateComponents(None);
        } else if let Some(due) = input.due_date {
            let comps = parsed_due_to_components(due);
            reminder.setDueDateComponents(Some(&comps));
        }

        if let Some(priority) = input.priority {
            reminder.setPriority(priority.to_ek());
        }

        if let Some(completed) = input.completed {
            reminder.setCompleted(completed);
            if completed {
                let now = NSDate::now();
                reminder.setCompletionDate(Some(&now));
            } else {
                reminder.setCompletionDate(None);
            }
        }

        if let Some(ref url_str) = input.url {
            if url_str.is_empty() {
                reminder.setURL(None);
            } else {
                let valid = validate_reminder_url(url_str)?;
                let url = NSURL::URLWithString(&NSString::from_str(valid))
                    .ok_or_else(|| anyhow!("Invalid URL '{valid}'"))?;
                reminder.setURL(Some(&url));
            }
        }

        store
            .saveReminder_commit_error(&reminder, true)
            .map_err(|e| anyhow!("Failed to update reminder: {}", e.localizedDescription()))?;

        Ok(reminder_to_model(&reminder))
    }
}

fn handle_delete_reminder(store: &EKEventStore, id: &str) -> Result<()> {
    unsafe {
        let reminder = find_reminder(store, id)?;
        store
            .removeReminder_commit_error(&reminder, true)
            .map_err(|e| anyhow!("Failed to delete reminder: {}", e.localizedDescription()))?;
        Ok(())
    }
}

unsafe fn find_calendar(store: &EKEventStore, id_or_title: &str) -> Result<Retained<EKCalendar>> {
    let calendars = store.calendarsForEntityType(EKEntityType::Reminder);
    for cal in calendars.iter() {
        if cal.calendarIdentifier().to_string() == id_or_title {
            return Ok(cal);
        }
    }

    let mut matches: Vec<Retained<EKCalendar>> = calendars
        .iter()
        .filter(|cal| cal.title().to_string().eq_ignore_ascii_case(id_or_title))
        .collect();

    match matches.len() {
        0 => bail!("Reminder list '{id_or_title}' not found"),
        1 => Ok(matches.pop().unwrap()),
        _ => {
            let choices: Vec<String> = matches
                .iter()
                .map(|c| {
                    let src = c
                        .source()
                        .map(|s| s.title().to_string())
                        .unwrap_or_else(|| "unknown".into());
                    format!("{} ({})", c.calendarIdentifier(), src)
                })
                .collect();
            bail!(
                "Ambiguous reminder list title '{id_or_title}'. Specify one of these list IDs instead: {}",
                choices.join(", ")
            )
        }
    }
}

unsafe fn find_reminder(store: &EKEventStore, id: &str) -> Result<Retained<EKReminder>> {
    let item = store
        .calendarItemWithIdentifier(&NSString::from_str(id))
        .ok_or_else(|| anyhow!("Reminder '{id}' not found"))?;
    item.downcast::<EKReminder>()
        .map_err(|_| anyhow!("Identifier '{id}' is not a reminder"))
}

unsafe fn calendar_to_model(cal: &EKCalendar, default_id: Option<&str>) -> ReminderList {
    let id = cal.calendarIdentifier().to_string();
    let is_default = default_id.is_some_and(|d| d == id);
    ReminderList {
        id,
        title: cal.title().to_string(),
        source: cal.source().map(|s| s.title().to_string()),
        is_default,
        allows_modifications: cal.allowsContentModifications(),
    }
}

unsafe fn reminder_to_model(rem: &EKReminder) -> Reminder {
    let (list_id, list_title) = rem
        .calendar()
        .map(|c| (c.calendarIdentifier().to_string(), c.title().to_string()))
        .unwrap_or_default();

    let due_date = rem
        .dueDateComponents()
        .and_then(|c| components_to_iso_string(&c));

    Reminder {
        id: rem.calendarItemIdentifier().to_string(),
        title: rem.title().to_string(),
        list_id,
        list_title,
        completed: rem.isCompleted(),
        priority: Priority::from_ek(rem.priority()),
        notes: rem.notes().map(|n| n.to_string()).filter(|s| !s.is_empty()),
        url: rem
            .URL()
            .and_then(|u| u.absoluteString())
            .map(|s| s.to_string()),
        due_date,
        completion_date: rem.completionDate().as_deref().and_then(nsdate_to_rfc3339),
        created_at: rem.creationDate().as_deref().and_then(nsdate_to_rfc3339),
        updated_at: rem
            .lastModifiedDate()
            .as_deref()
            .and_then(nsdate_to_rfc3339),
    }
}

unsafe fn parsed_due_to_components(due: ParsedDueDate) -> Retained<NSDateComponents> {
    let comps = NSDateComponents::new();
    comps.setCalendar(Some(&NSCalendar::currentCalendar()));
    comps.setYear(due.year as isize);
    comps.setMonth(due.month as isize);
    comps.setDay(due.day as isize);
    if let Some(hour) = due.hour {
        comps.setHour(hour as isize);
        comps.setMinute(due.minute.unwrap_or(0) as isize);
        comps.setSecond(due.second.unwrap_or(0) as isize);
    }
    comps
}

unsafe fn components_to_iso_string(comps: &NSDateComponents) -> Option<String> {
    let year = comps.year();
    let month = comps.month();
    let day = comps.day();
    if year == NSDateComponentUndefined
        || month == NSDateComponentUndefined
        || day == NSDateComponentUndefined
    {
        return None;
    }

    let hour = comps.hour();
    let minute = comps.minute();
    if hour == NSDateComponentUndefined || minute == NSDateComponentUndefined {
        return Some(format!("{year:04}-{month:02}-{day:02}"));
    }

    let cal = NSCalendar::currentCalendar();
    if let Some(date) = cal.dateFromComponents(comps) {
        if let Some(utc) = nsdate_to_utc(&date) {
            return Some(utc.with_timezone(&Local).to_rfc3339());
        }
    }

    let second = comps.second();
    let sec = if second == NSDateComponentUndefined {
        0
    } else {
        second
    };
    Some(format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{sec:02}"))
}

unsafe fn reminder_due_utc(rem: &EKReminder) -> Option<DateTime<Utc>> {
    let comps = rem.dueDateComponents()?;
    let cal = NSCalendar::currentCalendar();
    let date = cal.dateFromComponents(&comps)?;
    nsdate_to_utc(&date)
}

fn nsdate_to_utc(date: &NSDate) -> Option<DateTime<Utc>> {
    let secs_f64 = date.timeIntervalSince1970();
    let secs = secs_f64.trunc() as i64;
    let nanos = ((secs_f64.fract()) * 1_000_000_000.0).abs() as u32;
    DateTime::from_timestamp(secs, nanos)
}

fn nsdate_to_rfc3339(date: &NSDate) -> Option<String> {
    nsdate_to_utc(date).map(|dt| dt.with_timezone(&Local).to_rfc3339())
}
