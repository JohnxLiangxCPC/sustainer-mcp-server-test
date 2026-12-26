//! Explicit operations share their MCP schemas with the runtime validator.
use serde_json::{Value, json};
#[derive(Debug, Clone, Copy)]
enum Field {
    Int(i64, i64),
    Id,
    Body,
    Text(usize),
    Keys,
    Bool,
    Button,
}
impl Field {
    fn schema(self) -> Value {
        match self {
            Self::Int(min, max) => json!({"type":"integer","minimum":min,"maximum":max}),
            Self::Text(max) => json!({"type":"string","minLength":1,"maxLength":max}),
            Self::Keys => {
                json!({"type":"array","minItems":2,"maxItems":4,"items":{"type":"string","minLength":1,"maxLength":16}})
            }
            Self::Button => json!({"type":"string","enum":["left","middle","right"]}),
            Self::Bool => json!({"type":"boolean"}),
            Self::Body => json!({"type":"string","maxLength":65536}),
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
            Self::Button => matches!(v.as_str(), Some("left" | "middle" | "right")),
            Self::Bool => v.is_boolean(),
            Self::Body => v
                .as_str()
                .is_some_and(|s| s.len() <= 65536 && !s.contains('\0')),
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
    Create,"filesystem.file.create","Create a new UTF-8 workspace file without overwrite.",true,&[("name",Field::Text(255),true),("text",Field::Body,true)];
    Edit,"filesystem.file.edit","Replace the UTF-8 contents of an existing workspace file.",true,&[("name",Field::Text(255),true),("text",Field::Body,true)];
    Copy,"filesystem.file.copy","Copy one workspace file to a new name.",true,&[("name",Field::Text(255),true),("destination",Field::Text(255),true)];
    Rename,"filesystem.file.move","Rename a workspace file without replacing an existing destination.",true,&[("name",Field::Text(255),true),("destination",Field::Text(255),true)];
    List,"filesystem.directory.list","List up to 256 regular files in the configured workspace.",false,&[];
    Search,"filesystem.directory.search","Find regular workspace files by case-insensitive name substring.",false,&[("query",Field::Text(255),true)];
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
    Region,"desktop.screen.region","Capture a bounded physical pixel rectangle as PNG.",false,&[("x",POS,true),("y",POS,true),("width",SIZE,true),("height",SIZE,true)];
    Display,"desktop.screen.display","Capture one display by its recent display_id.",false,&[("display_id",Field::Id,true)];
    Windows,"desktop.window.list","List visible approved windows. References expire after 30 seconds.",false,&[];
    Capture,"desktop.window.capture","Capture the visible physical bounds of an observed window.",false,&[("window_id",Field::Id,true)];
}

impl Operation {
    pub fn workspace(self) -> bool {
        matches!(
            self,
            Self::Create
                | Self::Edit
                | Self::Copy
                | Self::Rename
                | Self::List
                | Self::Search
                | Self::Info
        )
    }
    pub fn process(self) -> bool {
        matches!(self, Self::Run | Self::Launch | Self::Status)
    }
    pub(super) fn extend(self, schema: &mut Value) {
        for &(key, kind, required) in self.fields() {
            schema["properties"][key] = kind.schema();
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
