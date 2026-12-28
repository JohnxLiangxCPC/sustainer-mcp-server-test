//! Explicit operations share their MCP schemas with the runtime validator.
use serde_json::{Value, json};
#[derive(Debug, Clone, Copy)]
enum Field {
    Int(i64, i64),
    Id,
    Body,
    Paths,
    Sha256,
    Text(usize),
    Keys,
    Bool,
    Button,
    UiAction,
    Number,
    Format,
    Space,
    Batch,
    TestFormat,
    Changes,
}
const UI_ACTIONS: &[&str] = &[
    "invoke",
    "focus",
    "toggle",
    "select",
    "expand",
    "collapse",
    "set_text",
    "set_value",
    "increment",
    "decrement",
    "scroll_up",
    "scroll_down",
    "scroll_left",
    "scroll_right",
];
impl Field {
    fn schema(self) -> Value {
        match self {
            Self::Int(min, max) => json!({"type":"integer","minimum":min,"maximum":max}),
            Self::Text(max) => json!({"type":"string","minLength":1,"maxLength":max}),
            Self::Keys => {
                json!({"type":"array","minItems":2,"maxItems":4,"items":{"type":"string","minLength":1,"maxLength":16}})
            }
            Self::UiAction => json!({"type":"string","enum":UI_ACTIONS}),
            Self::Space => {
                json!({"type":"string","enum":["desktop_px","window_px","capture_px"],"default":"desktop_px"})
            }
            Self::TestFormat => {
                json!({"type":"string","enum":["unittest","cargo"],"description":"Include test_report from standard text output. Check exit_code and truncation."})
            }
            Self::Changes => {
                let mut item = json!({"type":"object","properties":{},"required":[],"additionalProperties":false});
                for &(key, kind, required) in Operation::Replace.fields() {
                    if required {
                        item["properties"][key] = kind.schema();
                        item["required"].as_array_mut().unwrap().push(json!(key));
                    }
                }
                item["properties"]["old_text"]["minLength"] = json!(1);
                json!({"type":"array","minItems":1,"maxItems":32,"items":item})
            }
            Self::Batch => {
                let variants=STEPS.iter().map(|&(name,op)|{
                    let mut item=json!({"type":"object","properties":{"action":{"const":name,"type":"string"}},"required":["action"],"additionalProperties":false});
                    for &(key,kind,required) in op.fields(){
                        if key=="window_id"{continue}
                        item["properties"][key]=kind.schema();
                        if required{item["required"].as_array_mut().unwrap().push(json!(key));}
                    }
                    item
                }).collect::<Vec<_>>();
                json!({"type":"array","minItems":1,"maxItems":20,"items":{"oneOf":variants}})
            }
            Self::Format => json!({"type":"string","enum":["png","jpeg"],"default":"png"}),
            Self::Number => json!({"type":"number"}),
            Self::Button => json!({"type":"string","enum":["left","middle","right"]}),
            Self::Bool => json!({"type":"boolean"}),
            Self::Sha256 => json!({"type":"string","pattern":"^[A-Fa-f0-9]{64}$"}),
            Self::Body => json!({"type":"string","maxLength":65536}),
            Self::Paths => {
                json!({"type":"array","minItems":1,"maxItems":16,"uniqueItems":true,"items":Self::Text(1024).schema()})
            }
            Self::Id => json!({"type":"string","format":"uuid"}),
        }
    }
    fn accepts(self, v: &Value) -> bool {
        match self {
            Self::Int(min, max) => v.as_i64().is_some_and(|n| (min..=max).contains(&n)),
            Self::Text(max) => v.as_str().is_some_and(|s| {
                !s.is_empty() && s.encode_utf16().count() <= max && !s.contains('\0')
            }),
            Self::Keys => v.as_array().is_some_and(|a| {
                (2..=4).contains(&a.len()) && a.iter().all(|s| Self::Text(16).accepts(s))
            }),
            Self::UiAction => v.as_str().is_some_and(|s| UI_ACTIONS.contains(&s)),
            Self::Space => matches!(v.as_str(), Some("desktop_px" | "window_px" | "capture_px")),
            Self::TestFormat => matches!(v.as_str(), Some("unittest" | "cargo")),
            Self::Changes => v.as_array().is_some_and(|edits| {
                (1..=32).contains(&edits.len())
                    && edits.iter().enumerate().all(|(i, e)| {
                        Operation::Replace.accepts(e)
                            && e.get("task_id").is_none()
                            && e.get("dry_run").is_none()
                            && e["old_text"] != ""
                            && e["old_text"] != e["new_text"]
                            && !edits[..i].iter().any(|prev| prev["path"] == e["path"])
                    })
            }),
            Self::Batch => v.as_array().is_some_and(|steps| {
                (1..=20).contains(&steps.len())
                    && steps
                        .iter()
                        .all(|step| Operation::batch_action(step).is_some())
            }),
            Self::Format => matches!(v.as_str(), Some("png" | "jpeg")),
            Self::Number => v.as_f64().is_some_and(f64::is_finite),
            Self::Button => matches!(v.as_str(), Some("left" | "middle" | "right")),
            Self::Bool => v.is_boolean(),
            Self::Sha256 => v
                .as_str()
                .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())),
            Self::Body => v
                .as_str()
                .is_some_and(|s| s.len() <= 65536 && !s.contains('\0')),
            Self::Paths => v.as_array().is_some_and(|paths| {
                (1..=16).contains(&paths.len())
                    && paths
                        .iter()
                        .enumerate()
                        .all(|(i, p)| Self::Text(1024).accepts(p) && !paths[..i].contains(p))
            }),
            Self::Id => v.as_str().is_some_and(|s| uuid::Uuid::parse_str(s).is_ok()),
        }
    }
}
type Fields = &'static [(&'static str, Field, bool)];
const POS: Field = Field::Int(i32::MIN as i64, i32::MAX as i64);
const SIZE: Field = Field::Int(1, 32768);

macro_rules! operations {
    ($($kind:ident,$id:literal,$desc:literal,$change:literal,$fields:expr;)+)=>{
        #[derive(Clone,Copy,Debug,PartialEq,Eq)]
        pub enum Operation{$($kind,)+}
        impl Operation{
            pub const ALL:&'static [Self]=&[$(Self::$kind,)+];
            pub fn id(self)->&'static str{match self{$(Self::$kind=>concat!("common.",$id),)+}}
            pub fn description(self)->&'static str{match self{$(Self::$kind=>$desc,)+}}
            pub fn mutates(self)->bool{match self{$(Self::$kind=>$change,)+}}
            fn fields(self)->Fields{match self{$(Self::$kind=>$fields,)+}}
        }
    }
}

operations! {
    Actions,"desktop.actions.execute","Apply 1–20 authorized inputs to one focused window. Use capture_px with the latest capture_id. Set capture_after for a fresh image. Retry only with the same idempotency_key.",true,&[("window_id",Field::Id,true),("actions",Field::Batch,true),("space",Field::Space,false),("capture_id",Field::Id,false),("capture_after",Field::Bool,false),("format",Field::Format,false),("max_width",Field::Int(1,16384),false),("cursor",Field::Bool,false),("idempotency_key",Field::Id,false)];
    UiTree,"desktop.ui.snapshot","Observe the approved Windows accessibility tree. Returns short-lived elements and supported actions.",false,&[("window_id",Field::Id,true),("max_nodes",Field::Int(1,256),false),("depth",Field::Int(0,16),false)];
    UiSearch,"desktop.ui.search","Search the current snapshot by name, AutomationId or role.",false,&[("window_id",Field::Id,true),("query",Field::Text(256),false),("role",Field::Text(64),false),("limit",Field::Int(1,128),false)];
    UiExpand,"desktop.ui.expand","List the immediate children of an observed element in the snapshot.",false,&[("window_id",Field::Id,true),("element_id",Field::Id,true)];
    UiInspect,"desktop.ui.inspect","Inspect a cached element, including state and supported operations.",false,&[("window_id",Field::Id,true),("element_id",Field::Id,true)];
    UiRead,"desktop.ui.read_text","Read up to 65536 characters from a live unprotected text or value provider.",false,&[("window_id",Field::Id,true),("element_id",Field::Id,true),("offset",Field::Int(0,65535),false),("length",Field::Int(1,65536),false)];
    UiAction,"desktop.ui.action","Perform one advertised UIA action in the focused window. Refresh the window and tree after use.",true,&[("window_id",Field::Id,true),("element_id",Field::Id,true),("action",Field::UiAction,true),("text",Field::Body,false),("value",Field::Number,false)];
    SessionCreate,"terminal.session.create","Open a task-owned shell in the workspace using a configured shell name.",true,&[("shell",Field::Text(32),true)];
    SessionList,"terminal.session.list","List only this task’s shell sessions and current operation IDs.",false,&[];
    SessionClose,"terminal.session.close","Stop a shell, its active command and its managed processes.",true,&[("session_id",Field::Id,true)];
    Execute,"terminal.command.execute","Run a command in a persistent shell and wait for bounded stdout, stderr and exit code.",true,&[("session_id",Field::Id,true),("command",Field::Text(16384),true),("timeout_secs",Field::Int(1,1800),false),("test_format",Field::TestFormat,false)];
    Async,"terminal.command.execute_async","Run in the background. Poll the returned operation ID before reusing the shell.",true,&[("session_id",Field::Id,true),("command",Field::Text(16384),true),("timeout_secs",Field::Int(1,1800),false)];
    Output,"terminal.command.output","Poll the latest bounded stdout and stderr for one operation. Optional wait_ms waits for completion without cancelling.",false,&[("session_id",Field::Id,true),("operation_id",Field::Id,true),("wait_ms",Field::Int(0,10000),false),("test_format",Field::TestFormat,false)];
    JobStatus,"terminal.command.status","Check whether the latest command has finished and inspect its exit code. Optional wait_ms waits for completion without cancelling.",false,&[("session_id",Field::Id,true),("operation_id",Field::Id,true),("wait_ms",Field::Int(0,10000),false)];
    Cancel,"terminal.command.cancel","Cancel a running operation and terminate its shell to avoid reusing partial state.",true,&[("session_id",Field::Id,true),("operation_id",Field::Id,true)];
    GetDir,"terminal.directory.get","Get the live shell working directory.",false,&[("session_id",Field::Id,true)];
    SetDir,"terminal.directory.set","Enter an existing workspace directory. Use . for the workspace root.",true,&[("session_id",Field::Id,true),("path",Field::Text(1024),true)];
    UploadBegin,"transfer.upload.begin","Stage a workspace file. Declare byte length and optional SHA-256.",true,&[("path",Field::Text(1024),true),("size",Field::Int(0,67108864),true),("sha256",Field::Text(64),false)];
    UploadChunk,"transfer.upload.chunk","Append base64 bytes at the exact next offset. Limit 192 KiB decoded.",true,&[("upload_id",Field::Id,true),("offset",Field::Int(0,67108864),true),("data",Field::Text(262144),true)];
    UploadFinish,"transfer.upload.finish","Verify the upload and publish a new file under the workspace.",true,&[("upload_id",Field::Id,true)];
    UploadAbort,"transfer.upload.abort","Discard this task’s pending in-memory upload.",true,&[("upload_id",Field::Id,true)];
    Download,"transfer.download.chunk","Read up to 192 KiB as base64 at a workspace byte offset.",false,&[("path",Field::Text(1024),true),("offset",Field::Int(0,1073741824),true),("length",Field::Int(1,196608),false)];
    Digest,"transfer.file.info","Get size and SHA-256 of a regular workspace artifact up to 1 GiB.",false,&[("path",Field::Text(1024),true)];
    ProjectCreate,"filesystem.project.create_file","Create one new UTF-8 project file (up to 64 KiB). Use a relative / path. Set create_parents=true for missing directories. Never overwrites. Returns bytes and sha256.",true,&[("path",Field::Text(1024),true),("text",Field::Body,true),("create_parents",Field::Bool,false)];
    Create,"filesystem.file.create","Create a new UTF-8 workspace file without overwrite.",true,&[("name",Field::Text(255),true),("text",Field::Body,true)];
    Edit,"filesystem.file.edit","Replace the UTF-8 contents of an existing workspace file.",true,&[("name",Field::Text(255),true),("text",Field::Body,true)];
    Copy,"filesystem.file.copy","Copy one workspace file to a new name.",true,&[("name",Field::Text(255),true),("destination",Field::Text(255),true)];
    Rename,"filesystem.file.move","Rename a workspace file without replacing an existing destination.",true,&[("name",Field::Text(255),true),("destination",Field::Text(255),true)];
    List,"filesystem.directory.list","List up to 256 regular files in the configured workspace.",false,&[];
    Search,"filesystem.directory.search","Find regular workspace files by case-insensitive name substring.",false,&[("query",Field::Text(255),true)];
    Tree,"filesystem.directory.tree","Inspect a bounded workspace tree. Omit path for the root. Depth defaults to 3, limit to 128. Narrow the subtree when truncated.",false,&[("path",Field::Text(1024),false),("depth",Field::Int(1,8),false),("limit",Field::Int(1,256),false)];
    ReadLines,"filesystem.file.read_lines","Read complete UTF-8 lines from a nested workspace file (1 MiB max). Start at line 1, default 100 lines, up to 64 KiB. Pass sha256 back as expected_sha256 to continue.",false,&[("path",Field::Text(1024),true),("start_line",Field::Int(1,1048577),false),("limit",Field::Int(1,500),false),("expected_sha256",Field::Sha256,false)];
    TextSearch,"filesystem.text.search","Find literal, case-sensitive text in 1–16 workspace UTF-8 files (1 MiB each). Returns the first hit per matching line, 1-based character columns and SHA-256 revisions.",false,&[("paths",Field::Paths,true),("query",Field::Text(256),true),("limit",Field::Int(1,100),false)];
    ApplyChanges,"filesystem.project.apply_changes","Preview 1-32 distinct existing files, one exact replacement per file. All revisions are checked before writing. Set dry_run=false to commit. I/O interruptions may leave partial changes. Verify files before retrying.",true,&[("changes",Field::Changes,true),("dry_run",Field::Bool,false)];
    Replace,"filesystem.file.replace","Replace exactly one literal UTF-8 fragment in a workspace file. Pass its SHA-256 from read_lines or text.search. Preview by default. Set dry_run=false to commit. Reject missing or ambiguous matches.",true,&[("path",Field::Text(1024),true),("expected_sha256",Field::Sha256,true),("old_text",Field::Body,true),("new_text",Field::Body,true),("dry_run",Field::Bool,false)];
    Info,"filesystem.file.info","Get the byte length of a single regular workspace file.",false,&[("name",Field::Text(255),true)];
    Launch,"system.application.launch","Launch an approved application once. The application survives task completion.",true,&[("profile",Field::Text(64),true)];
    Status,"system.application.status","Query a configured application launched by this server.",false,&[("profile",Field::Text(64),true)];
    Run,"system.command.run","Run one administrator-defined command by profile name.",true,&[("profile",Field::Text(64),true)];
    Focus,"desktop.window.focus","Request foreground activation for one approved window.",true,&[("window_id",Field::Id,true)];
    Move,"desktop.mouse.move","Move to physical desktop coordinates.",true,&[("window_id",Field::Id,true),("x",POS,true),("y",POS,true)];
    Click,"desktop.mouse.click","Click a point using the selected button. Count defaults to one.",true,&[("window_id",Field::Id,true),("x",POS,true),("y",POS,true),("button",Field::Button,false),("count",Field::Int(1,3),false)];
    Drag,"desktop.mouse.drag","Drag from x,y to end_x,end_y. Steps default to 16.",true,&[("window_id",Field::Id,true),("x",POS,true),("y",POS,true),("button",Field::Button,false),("end_x",POS,true),("end_y",POS,true),("steps",Field::Int(1,128),false),("duration_ms",Field::Int(0,5000),false)];
    Scroll,"desktop.mouse.scroll","Scroll in signed wheel detents. Positive means up or right.",true,&[("window_id",Field::Id,true),("x",POS,true),("y",POS,true),("amount",Field::Int(-100,100),true),("horizontal",Field::Bool,false)];
    Type,"desktop.keyboard.type","Type printable Unicode text. Use press for control keys.",true,&[("window_id",Field::Id,true),("text",Field::Text(1024),true)];
    Press,"desktop.keyboard.press","Press a named key with optional bounded hold.",true,&[("window_id",Field::Id,true),("key",Field::Text(16),true),("hold_ms",Field::Int(0,3000),false)];
    Hotkey,"desktop.keyboard.hotkey","Press modifiers followed by one key, then release in reverse order.",true,&[("window_id",Field::Id,true),("keys",Field::Keys,true)];
    Observe,"desktop.screen.observe","List displays and cursor in signed physical desktop pixels.",false,&[];
    Region,"desktop.screen.region","Capture a bounded physical pixel rectangle as PNG or JPEG. Optional max_width preserves aspect ratio.",false,&[("x",POS,true),("y",POS,true),("width",SIZE,true),("height",SIZE,true),("format",Field::Format,false),("max_width",Field::Int(1,16384),false),("cursor",Field::Bool,false)];
    Display,"desktop.screen.display","Capture one display by its recent display_id.",false,&[("display_id",Field::Id,true),("format",Field::Format,false),("max_width",Field::Int(1,16384),false),("cursor",Field::Bool,false)];
    Windows,"desktop.window.list","List approved windows including native dialogs, menus and owned popups. References expire after 30 seconds.",false,&[];
    Capture,"desktop.window.capture","Capture the visible physical bounds of an observed window.",false,&[("window_id",Field::Id,true),("format",Field::Format,false),("max_width",Field::Int(1,16384),false),("cursor",Field::Bool,false)];
}

const STEPS: &[(&str, Operation)] = &[
    ("move", Operation::Move),
    ("click", Operation::Click),
    ("drag", Operation::Drag),
    ("scroll", Operation::Scroll),
    ("type", Operation::Type),
    ("press", Operation::Press),
    ("hotkey", Operation::Hotkey),
];

impl Operation {
    pub fn batch_action(step: &Value) -> Option<Self> {
        let name = step.get("action")?.as_str()?;
        let op = STEPS.iter().find(|(s, _)| *s == name)?.1;
        let map = step.as_object()?;
        let fields = op.fields();
        let valid = map
            .keys()
            .all(|k| k == "action" || k != "window_id" && fields.iter().any(|f| f.0 == k))
            && fields.iter().all(|(k, kind, required)| {
                *k == "window_id" || map.get(*k).map_or(!required, |v| kind.accepts(v))
            });
        valid.then_some(op)
    }
    pub fn ui(self) -> bool {
        matches!(
            self,
            Self::UiTree
                | Self::UiSearch
                | Self::UiExpand
                | Self::UiInspect
                | Self::UiRead
                | Self::UiAction
        )
    }
    pub fn terminal(self) -> bool {
        matches!(
            self,
            Self::SessionCreate
                | Self::SessionList
                | Self::SessionClose
                | Self::Execute
                | Self::Async
                | Self::Output
                | Self::JobStatus
                | Self::Cancel
                | Self::GetDir
                | Self::SetDir
        )
    }
    pub fn transfer(self) -> bool {
        matches!(
            self,
            Self::UploadBegin
                | Self::UploadChunk
                | Self::UploadFinish
                | Self::UploadAbort
                | Self::Download
                | Self::Digest
        )
    }
    pub fn workspace(self) -> bool {
        self.terminal()
            || self.transfer()
            || matches!(
                self,
                Self::Create
                    | Self::Edit
                    | Self::Copy
                    | Self::Rename
                    | Self::List
                    | Self::Search
                    | Self::Tree
                    | Self::ProjectCreate
                    | Self::ApplyChanges
                    | Self::ReadLines
                    | Self::TextSearch
                    | Self::Replace
                    | Self::Info
            )
    }
    pub fn process(self) -> bool {
        matches!(self, Self::Run | Self::Launch | Self::Status)
    }
    pub(super) fn extend(self, schema: &mut Value) {
        for &(key, kind, required) in self.fields() {
            schema["properties"][key] = kind.schema();
            if matches!(self, Self::Replace | Self::ApplyChanges) && key == "dry_run" {
                schema["properties"][key]["default"] = json!(true);
            }
            if self == Self::Replace && key == "old_text" {
                schema["properties"][key]["minLength"] = json!(1);
            }
            if required {
                schema["required"].as_array_mut().unwrap().push(json!(key));
            }
        }
    }
    pub(super) fn accepts(self, args: &Value) -> bool {
        let Some(map) = args.as_object() else {
            return false;
        };
        let fields = self.fields();
        map.keys()
            .all(|k| k == "task_id" || fields.iter().any(|f| f.0 == k))
            && fields
                .iter()
                .all(|(k, kind, required)| map.get(*k).map_or(!required, |v| kind.accepts(v)))
    }
}
