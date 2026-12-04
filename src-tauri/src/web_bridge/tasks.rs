//! Asynchronous allowlisted presets. HTTP/MCP session loss is not process ownership.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}},
    thread,
    time::Duration,
};
use base64::Engine as _;

use super::{
    gateway::{OutputObserver, PresetCommand, preset_command, run_command_observed},
    oauth::now_unix_ms,
};

const MAX_TASKS: usize = 32;
const STREAM_CAPACITY: usize = 512 * 1024;
const DEFAULT_TIMEOUT_SECS: u64 = 600;
const MAX_TIMEOUT_SECS: u64 = 3600;
const MAX_READ_BYTES: usize = 32 * 1024;

pub(super) fn is_task_tool(name: &str) -> bool {
    matches!(name, "start_preset_task" | "list_preset_tasks" | "get_preset_task" |
        "read_preset_output" | "cancel_preset_task")
}

pub(super) fn add_tools(list: &mut Vec<Value>, presets: &[PresetCommand], has_tasks: bool) {
    if presets.is_empty() && !has_tasks { return; }
    if !presets.is_empty() {
        let names: Vec<&str> = presets.iter().map(|p| p.name.as_str()).collect();
        list.push(json!({
            "name":"start_preset_task",
            "description":"Start a locally allowlisted preset without waiting for completion. Use a unique request_key for each intended execution; retry with the same key to avoid duplicate runs. No arbitrary executable or arguments are accepted. Poll status and read output incrementally using task_id.",
            "inputSchema":{"type":"object","properties":{
                "name":{"type":"string","enum":names},
                "request_key":{"type":"string","minLength":1,"maxLength":128},
                "timeout_seconds":{"type":"integer","minimum":1,"maximum":MAX_TIMEOUT_SECS,"default":DEFAULT_TIMEOUT_SECS}
            },"required":["name","request_key"],"additionalProperties":false},
            "annotations":{"readOnlyHint":false,"openWorldHint":false}
        }));
    }
    list.push(json!({
        "name":"list_preset_tasks",
        "description":"List your recent asynchronous preset tasks in this workspace. A new MCP session with the same authenticated identity can recover task IDs. No task from another identity is listed.",
        "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
        "annotations":{"readOnlyHint":true,"openWorldHint":false}
    }));
    list.push(json!({
        "name":"get_preset_task",
        "description":"Check an owned preset task's current status, exit code, timing and output offsets. Starting/running are non-terminal; do not start a duplicate task.",
        "inputSchema":{"type":"object","properties":{"task_id":{"type":"string"}},"required":["task_id"],"additionalProperties":false},
        "annotations":{"readOnlyHint":true,"openWorldHint":false}
    }));
    list.push(json!({
        "name":"read_preset_output",
        "description":"Read a bounded page of an owned task's stdout or stderr, including while running. Use next_offset for continuation, and inspect lost_bytes if the oldest retained output was evicted. Offsets count raw bytes. Optional base64 preserves exact bytes; text is lossy UTF-8.",
        "inputSchema":{"type":"object","properties":{
            "task_id":{"type":"string"},"stream":{"type":"string","enum":["stdout","stderr"]},
            "offset":{"type":"integer","minimum":0,"default":0},
            "limit_bytes":{"type":"integer","minimum":1,"maximum":MAX_READ_BYTES,"default":16384},
            "encoding":{"type":"string","enum":["text","base64"],"default":"text"}
        },"required":["task_id","stream"],"additionalProperties":false},
        "annotations":{"readOnlyHint":true,"openWorldHint":false}
    }));
    list.push(json!({
        "name":"cancel_preset_task",
        "description":"Request cancellation of your owned task. Poll until terminal; cancellation does not imply immediate termination.",
        "inputSchema":{"type":"object","properties":{"task_id":{"type":"string"}},"required":["task_id"],"additionalProperties":false},
        "annotations":{"readOnlyHint":false,"destructiveHint":true,"openWorldHint":false}
    }));
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum State { Starting, Running, Succeeded, Failed, Cancelled, TimedOut }
impl State {
    fn terminal(self) -> bool { !matches!(self, Self::Starting | Self::Running) }
}

#[derive(Default)]
struct Stream {
    bytes: VecDeque<u8>,
    total: u64,
}
impl Stream {
    fn append(&mut self, bytes: &[u8]) {
        self.total = self.total.saturating_add(bytes.len() as u64);
        let bytes = if bytes.len() > STREAM_CAPACITY { &bytes[bytes.len()-STREAM_CAPACITY..] } else { bytes };
        let excess = (self.bytes.len() + bytes.len()).saturating_sub(STREAM_CAPACITY);
        self.bytes.drain(..excess);
        self.bytes.extend(bytes.iter().copied());
    }
    fn start(&self) -> u64 { self.total.saturating_sub(self.bytes.len() as u64) }
    fn page(&self, offset: u64, limit: usize, encoding: Encoding, terminal: bool) -> Result<Value, String> {
        if offset > self.total { return Err("Offset exceeds total bytes received".into()); }
        let start = self.start();
        let actual = offset.max(start);
        let bytes: Vec<u8> = self.bytes.iter().skip((actual-start) as usize).take(limit).copied().collect();
        let next = actual + bytes.len() as u64;
        let output = match encoding {
            Encoding::Text => String::from_utf8_lossy(&bytes).into_owned(),
            Encoding::Base64 => base64::engine::general_purpose::STANDARD.encode(&bytes),
        };
        Ok(json!({"offset":actual,"next_offset":next,"retained_from":start,"total_bytes":self.total,
            "lost_bytes":actual-offset,"returned_bytes":bytes.len(),"encoding":encoding,"output":output,
            "has_more":next<self.total,"terminal":terminal,"eof":terminal && next==self.total}))
    }
}

struct Task {
    id: String,
    owner: String,
    request_key: String,
    preset: String,
    timeout_seconds: u64,
    created_at_ms: u64,
    started_at_ms: Option<u64>,
    finished_at_ms: Option<u64>,
    state: State,
    exit_code: Option<i32>,
    error: Option<String>,
    cancel: Arc<AtomicBool>,
    stdout: Stream,
    stderr: Stream,
}
impl Task {
    fn snapshot(&self) -> Value {
        json!({"task_id":self.id,"preset":self.preset,"request_key":self.request_key,
            "state":self.state,"terminal":self.state.terminal(),"exit_code":self.exit_code,
            "error":self.error,"timeout_seconds":self.timeout_seconds,"created_at_ms":self.created_at_ms,
            "started_at_ms":self.started_at_ms,"finished_at_ms":self.finished_at_ms,
            "cancellation_requested":self.cancel.load(Ordering::Acquire),
            "stdout":{"total_bytes":self.stdout.total,"retained_from":self.stdout.start()},
            "stderr":{"total_bytes":self.stderr.total,"retained_from":self.stderr.start()}})
    }
    fn settle(&mut self, state: State, exit_code: Option<i32>, error: Option<String>) {
        self.state = state;
        self.exit_code = exit_code;
        self.error = error;
        self.finished_at_ms = Some(now_unix_ms());
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartArgs {
    name: String,
    request_key: String,
    timeout_seconds: Option<u64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdArgs { task_id: String }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all="snake_case")]
enum OutputStream { Stdout, Stderr }
#[derive(Clone, Copy, Deserialize, Serialize, Default)]
#[serde(rename_all="snake_case")]
enum Encoding { #[default] Text, Base64 }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    task_id: String,
    stream: OutputStream,
    #[serde(default)]
    offset: u64,
    limit_bytes: Option<usize>,
    #[serde(default)]
    encoding: Encoding,
}
fn parse<T: serde::de::DeserializeOwned>(args: &Value) -> Result<T,String> {
    serde_json::from_value(if args.is_null() {json!({})} else {args.clone()})
        .map_err(|_| "Invalid preset task arguments".into())
}

#[derive(Default)]
pub(super) struct PresetTasks {
    tasks: BTreeMap<String, Arc<Mutex<Task>>>,
}
impl PresetTasks {
    pub(super) fn has_tasks(&self) -> bool { !self.tasks.is_empty() }
    pub(super) fn summaries(&self) -> Vec<Value> {
        let mut result: Vec<_> = self.tasks.values().filter_map(|t| t.lock().ok()).map(|t|
            json!({"task_id":t.id,"preset":t.preset,"state":t.state,"terminal":t.state.terminal(),
                "exit_code":t.exit_code,"created_at_ms":t.created_at_ms,
                "finished_at_ms":t.finished_at_ms,"cancellation_requested":t.cancel.load(Ordering::Acquire),
                "stdout_bytes":t.stdout.total,"stderr_bytes":t.stderr.total})).collect();
        result.sort_by_key(|t| std::cmp::Reverse(t["created_at_ms"].as_u64().unwrap_or(0)));
        result
    }
    pub(super) fn cancel_local(&self, id: &str) -> Result<(), String> {
        let task = self.tasks.get(id).ok_or("Task unavailable")?.lock().map_err(|_| "Task unavailable")?;
        if !task.state.terminal() { task.cancel.store(true,Ordering::Release); }
        Ok(())
    }
    // Registry membership is scoped to the active workspace generation.
    pub(super) fn cancel_owner(&self, owner: &str) {
        for record in self.tasks.values() {
            if let Ok(task) = record.lock() {
                if task.owner == owner && !task.state.terminal() {
                    task.cancel.store(true, Ordering::Release);
                }
            }
        }
    }

    pub(super) fn cancel_active_workspace(&self) {
        for task in self.tasks.values() {
            if let Ok(task) = task.lock() {
                if !task.state.terminal() { task.cancel.store(true, Ordering::Release); }
            }
        }
    }
    pub(super) fn cancel_and_clear(&mut self) { self.cancel_active_workspace(); self.tasks.clear(); }
    fn owned(&self, owner: &str, id: &str) -> Result<std::sync::MutexGuard<'_,Task>,String> {
        let task = self.tasks.get(id).ok_or("Task unavailable")?.lock().map_err(|_| "Task unavailable")?;
        if task.owner != owner {return Err("Task unavailable".into());}
        Ok(task)
    }
    pub(super) fn call(&mut self, owner: &str, name: &str, args: &Value, presets: &[PresetCommand],
        root: Option<&Path>, workspace_cancelled: &Arc<AtomicBool>, slot: &Arc<Mutex<()>>) -> Result<Value,String> {
        match name {
            "start_preset_task" => {
                let args: StartArgs = parse(args)?;
                self.start(owner,args,presets,root,workspace_cancelled,slot)
            },
            "list_preset_tasks" => {
                let _: ListArgs = parse(args)?;
                let mut result: Vec<_> = self.tasks.values().filter_map(|t| t.lock().ok())
                    .filter(|t| t.owner==owner).map(|t| t.snapshot()).collect();
                result.sort_by_key(|t| std::cmp::Reverse(t["created_at_ms"].as_u64().unwrap_or(0)));
                Ok(json!({"tasks":result}))
            },
            "get_preset_task" => {
                let args: IdArgs = parse(args)?;
                Ok(self.owned(owner,&args.task_id)?.snapshot())
            },
            "cancel_preset_task" => {
                let args: IdArgs = parse(args)?;
                let task=self.owned(owner,&args.task_id)?;
                if !task.state.terminal() {task.cancel.store(true,Ordering::Release);}
                Ok(task.snapshot())
            },
            "read_preset_output" => {
                let args: ReadArgs = parse(args)?;
                let limit=args.limit_bytes.unwrap_or(16*1024);
                if limit==0 || limit>MAX_READ_BYTES { return Err("Output page limit is invalid".into()); }
                let task=self.owned(owner,&args.task_id)?;
                let stream=match args.stream {OutputStream::Stdout=>&task.stdout,OutputStream::Stderr=>&task.stderr};
                stream.page(args.offset,limit,args.encoding,task.state.terminal())
            },
            _=>Err("Unknown preset task tool".into()),
        }
    }

    fn start(&mut self, owner:&str,args:StartArgs,presets:&[PresetCommand],root:Option<&Path>,
        workspace_cancelled:&Arc<AtomicBool>,slot:&Arc<Mutex<()>>) -> Result<Value,String> {
        let key=args.request_key.trim();
        if key.is_empty() || key.len()>128 || key.chars().any(char::is_control) {return Err("Invalid request_key".into());}
        let timeout=args.timeout_seconds.unwrap_or(DEFAULT_TIMEOUT_SECS);
        if !(1..=MAX_TIMEOUT_SECS).contains(&timeout) {return Err("Timeout outside allowed range".into());}
        // A retry must resolve the original task, even after preset definitions change.
        for record in self.tasks.values() {
            let t=record.lock().map_err(|_| "Task unavailable")?;
            if t.owner==owner && t.request_key==key {
                if !t.preset.eq_ignore_ascii_case(args.name.trim()) || t.timeout_seconds!=timeout {
                    return Err("request_key was already used for a different task".into());
                }
                return Ok(t.snapshot());
            }
        }
        let preset=presets.iter().find(|p| p.name.eq_ignore_ascii_case(args.name.trim()))
            .ok_or("Preset not found in allowlist")?.clone();
        let root=root.ok_or("Workspace root is unavailable")?.to_path_buf();
        if workspace_cancelled.load(Ordering::Acquire) {return Err("Workspace is no longer active".into());}
        if self.tasks.len()>=MAX_TASKS {
            let oldest=self.tasks.iter().filter_map(|(id,t)| {
                let t=t.lock().ok()?;
                t.state.terminal().then_some((id.clone(),t.created_at_ms))
            }).min_by_key(|(_,ms)| *ms).map(|(id,_)| id);
            self.tasks.remove(&oldest.ok_or("Task capacity reached")?);
        }
        let id=crate::security::random_prefixed_id("gb-task-");
        let record=Arc::new(Mutex::new(Task{
            id:id.clone(),owner:owner.into(),request_key:key.into(),preset:preset.name.clone(),
            timeout_seconds:timeout,created_at_ms:now_unix_ms(),started_at_ms:None,finished_at_ms:None,
            state:State::Starting,exit_code:None,error:None,cancel:Arc::new(AtomicBool::new(false)),
            stdout:Stream::default(),stderr:Stream::default(),
        }));
        self.tasks.insert(id,Arc::clone(&record));
        let worker=Arc::clone(&record);
        let workspace_cancelled=Arc::clone(workspace_cancelled);
        let slot=Arc::clone(slot);
        if thread::Builder::new().name("gwb-preset-task".into()).spawn(move ||
            execute(worker,preset,root,timeout,workspace_cancelled,slot)).is_err() {
            if let Ok(mut task)=record.lock() {task.settle(State::Failed,None,Some("Cannot start worker".into()));}
        }
        let snapshot=record.lock().map_err(|_| "Task unavailable")?.snapshot();
        Ok(snapshot)
    }
}

fn execute(record:Arc<Mutex<Task>>,preset:PresetCommand,root:PathBuf,timeout:u64,
    workspace_cancelled:Arc<AtomicBool>,slot:Arc<Mutex<()>>) {
    let Ok(_guard)=slot.try_lock() else {
        if let Ok(mut task)=record.lock(){task.settle(State::Failed,None,Some("Another preset command is running".into()));}
        return;
    };
    let cancel=match record.lock() {
        Ok(mut task)=>{
            if task.cancel.load(Ordering::Acquire)||workspace_cancelled.load(Ordering::Acquire) {
                task.settle(State::Cancelled,None,None);return;
            }
            task.state=State::Running;task.started_at_ms=Some(now_unix_ms());Arc::clone(&task.cancel)
        },
        Err(_)=>return,
    };
    let reader=Arc::clone(&record);
    let observer:OutputObserver=Arc::new(move |stderr,bytes| {
        if let Ok(mut task)=reader.lock() {
            if stderr {task.stderr.append(bytes);} else {task.stdout.append(bytes);}
        }
    });
    let cancelled=|| cancel.load(Ordering::Acquire)||workspace_cancelled.load(Ordering::Acquire);
    let result=run_command_observed(preset_command(&preset),&root,Duration::from_secs(timeout),1,1,&cancelled,Some(observer));
    if let Ok(mut task)=record.lock() {
        match result {
            Ok(output) => {
                let state=if output.cancelled {State::Cancelled} else if output.timed_out {State::TimedOut}
                    else if output.success(){State::Succeeded}else{State::Failed};
                task.settle(state,output.exit_code,None);
            },
            Err(error) => task.settle(if cancelled(){State::Cancelled}else{State::Failed},None,Some(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_output_reports_eviction_and_cursor() {
        let mut stream=Stream::default();
        stream.append(&vec![b'a';STREAM_CAPACITY]);
        stream.append(b"tail");
        assert_eq!(stream.start(),4);
        let page=stream.page(0,8,Encoding::Text,false).unwrap();
        assert_eq!(page["lost_bytes"],4);
        assert_eq!(page["next_offset"],12);
        let tail=stream.page(stream.total-4,4,Encoding::Text,true).unwrap();
        assert_eq!(tail["output"],"tail");
        assert_eq!(tail["eof"],true);
    }

    #[cfg(windows)]
    #[test]
    fn tasks_stream_reconnect_deduplicate_isolate_and_cancel() {
        let mut tasks=PresetTasks::default();
        let preset=PresetCommand{name:"stream".into(),command:"powershell.exe".into(),
            args:vec!["-NoProfile".into(),"-NonInteractive".into(),"-Command".into(),
                "[Console]::WriteLine('first'); Start-Sleep -Seconds 3; [Console]::WriteLine('last')".into()],
            description:String::new()};
        let root=std::env::current_dir().unwrap();
        let workspace=Arc::new(AtomicBool::new(false));
        let slot=Arc::new(Mutex::new(()));
        let presets=[preset];
        let mut call=|owner:&str,name:&str,args:Value| tasks.call(owner,name,&args,&presets,Some(&root),&workspace,&slot);
        let start=json!({"name":"stream","request_key":"unique","timeout_seconds":10});
        let first=call("client-a","start_preset_task",start.clone()).unwrap();
        let id=first["task_id"].as_str().unwrap().to_owned();
        let second=call("client-a","start_preset_task",start).unwrap();
        assert_eq!(second["task_id"],id);
        assert!(call("client-b","get_preset_task",json!({"task_id":id})).is_err());
        let deadline=std::time::Instant::now()+Duration::from_secs(5);
        loop {
            let page=call("client-a","read_preset_output",json!({"task_id":id,"stream":"stdout"})).unwrap();
            if page["output"].as_str().unwrap().contains("first") {
                assert_eq!(page["terminal"],false);
                break;
            }
            assert!(std::time::Instant::now()<deadline,"no live output: {page}");
            thread::sleep(Duration::from_millis(30));
        }
        let listed=call("client-a","list_preset_tasks",json!({})).unwrap();
        assert_eq!(listed["tasks"].as_array().unwrap().len(),1);
        call("client-a","cancel_preset_task",json!({"task_id":id})).unwrap();
        let deadline=std::time::Instant::now()+Duration::from_secs(5);
        loop {
            let state=call("client-a","get_preset_task",json!({"task_id":id})).unwrap();
            if state["terminal"]==true {assert_eq!(state["state"],"cancelled");break;}
            assert!(std::time::Instant::now()<deadline,"task did not cancel");
            thread::sleep(Duration::from_millis(30));
        }
    }
}
