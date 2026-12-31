//! Capability schema generation and formatting for CLI tools.

use serde::{Deserialize, Serialize};

use crate::{
    output::{Envelope, OutputMode},
    ui,
};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CapabilitySchema {
    pub schema_version: u32,
    pub tool: String,
    pub output: String,
    pub formats: Vec<String>,
    pub global_flags: Vec<String>,
    pub commands: Vec<CommandCapability>,
    pub extras: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CommandCapability {
    pub name: String,
    pub arguments: Vec<ArgumentCapability>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ArgumentCapability {
    pub name: String,
    pub long: Option<String>,
    pub required: bool,
}

pub fn from_clap(tool: impl Into<String>, cmd: &clap::Command) -> CapabilitySchema {
    let mut cmd = cmd.clone();
    cmd.build();

    let mut commands = Vec::new();
    collect_commands(&cmd, None, &mut commands);

    CapabilitySchema {
        schema_version: 1,
        tool: tool.into(),
        output: "rhizome envelope".to_owned(),
        formats: vec!["table".to_owned(), "json".to_owned(), "toon".to_owned()],
        global_flags: vec![
            "--robot".to_owned(),
            "--format".to_owned(),
            "--quiet".to_owned(),
            "--stats".to_owned(),
        ],
        commands,
        extras: None,
    }
}

fn collect_commands(cmd: &clap::Command, prefix: Option<&str>, out: &mut Vec<CommandCapability>) {
    for sub in cmd
        .get_subcommands()
        .filter(|sub| !sub.is_hide_set() && sub.get_name() != "help")
    {
        let full_name = match prefix {
            Some(p) => format!("{p} {}", sub.get_name()),
            None => sub.get_name().to_owned(),
        };
        let has_nested = sub
            .get_subcommands()
            .any(|nested| !nested.is_hide_set() && nested.get_name() != "help");
        if has_nested {
            collect_commands(sub, Some(&full_name), out);
        } else {
            let arguments = sub
                .get_arguments()
                .filter(|arg| {
                    !arg.is_hide_set()
                        && !arg.is_global_set()
                        && arg.get_id() != "help"
                        && arg.get_id() != "version"
                })
                .map(|arg| ArgumentCapability {
                    name: arg.get_id().to_string(),
                    long: arg.get_long().map(str::to_owned),
                    required: arg.is_required_set(),
                })
                .collect();
            out.push(CommandCapability {
                name: full_name,
                arguments,
            });
        }
    }
}

pub fn format_capabilities(
    schema: &CapabilitySchema,
    mode: OutputMode,
) -> serde_json::Result<String> {
    if mode == OutputMode::Table {
        let rows: Vec<Vec<String>> = schema
            .commands
            .iter()
            .map(|cmd| {
                let args = cmd
                    .arguments
                    .iter()
                    .map(|arg| match &arg.long {
                        Some(long) => format!("--{long}"),
                        None => arg.name.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let required = cmd
                    .arguments
                    .iter()
                    .filter(|arg| arg.required)
                    .map(|arg| match &arg.long {
                        Some(long) => format!("--{long}"),
                        None => arg.name.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                vec![cmd.name.clone(), args, required]
            })
            .collect();

        let mut out = String::new();
        out.push_str(&format!("tool: {}\n", schema.tool));
        out.push_str(&format!("schema_version: {}\n", schema.schema_version));
        out.push_str(&format!("output: {}\n", schema.output));
        out.push_str(&format!("formats: {}\n", schema.formats.join(", ")));
        if !rows.is_empty() {
            out.push('\n');
            out.push_str(&ui::table(&["Command", "Arguments", "Required"], &rows));
        }
        return Ok(out);
    }

    Envelope::success(schema).serialize(mode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{Arg, Command};

    fn sample_command() -> Command {
        Command::new("seeds")
            .subcommand(
                Command::new("add")
                    .arg(Arg::new("title").required(true))
                    .arg(Arg::new("priority").long("priority").required(false)),
            )
            .subcommand(Command::new("list"))
    }

    #[test]
    fn from_clap_extracts_commands_and_arguments() {
        let schema = from_clap("seeds", &sample_command());
        assert_eq!(schema.schema_version, 1);
        assert_eq!(schema.tool, "seeds");
        assert_eq!(schema.output, "rhizome envelope");
        assert_eq!(schema.formats, vec!["table", "json", "toon"]);
        assert_eq!(
            schema.global_flags,
            vec!["--robot", "--format", "--quiet", "--stats"]
        );
        assert_eq!(schema.commands.len(), 2);

        assert_eq!(schema.commands[0].name, "add");
        assert_eq!(
            schema.commands[0].arguments,
            vec![
                ArgumentCapability {
                    name: "title".to_owned(),
                    long: None,
                    required: true,
                },
                ArgumentCapability {
                    name: "priority".to_owned(),
                    long: Some("priority".to_owned()),
                    required: false,
                },
            ]
        );
        assert_eq!(schema.commands[1].name, "list");
        assert!(schema.commands[1].arguments.is_empty());
    }

    #[test]
    fn format_capabilities_renders_table_json_and_toon() {
        let schema = from_clap("seeds", &sample_command());

        let table = format_capabilities(&schema, OutputMode::Table).unwrap();
        assert!(table.contains("tool: seeds"));
        assert!(table.contains("schema_version: 1"));
        assert!(table.contains("output: rhizome envelope"));
        assert!(table.contains("formats: table, json, toon"));
        assert!(table.contains("Command"));
        assert!(table.contains("add"));
        assert!(table.contains("--priority"));

        let json = format_capabilities(&schema, OutputMode::Json).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["data"]["tool"], "seeds");
        assert_eq!(parsed["data"]["schema_version"], 1);

        let toon = format_capabilities(&schema, OutputMode::Toon).unwrap();
        assert!(toon.contains("seeds"));
        assert!(toon.contains("schema_version"));
    }

    #[test]
    fn from_clap_recurses_nested_subcommands_and_filters_global_flags() {
        let cmd = Command::new("canopy")
            .arg(Arg::new("robot").long("robot").global(true))
            .arg(Arg::new("format").long("format").global(true))
            .arg(Arg::new("quiet").long("quiet").global(true))
            .subcommand(
                Command::new("todo")
                    .subcommand(
                        Command::new("add")
                            .arg(Arg::new("title").required(true))
                            .arg(Arg::new("tag").long("tag")),
                    )
                    .subcommand(Command::new("list")),
            )
            .subcommand(Command::new("status"));

        let schema = from_clap("canopy", &cmd);
        let names: Vec<&str> = schema.commands.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["todo add", "todo list", "status"]);

        assert_eq!(
            schema.commands[0].arguments,
            vec![
                ArgumentCapability {
                    name: "title".to_owned(),
                    long: None,
                    required: true,
                },
                ArgumentCapability {
                    name: "tag".to_owned(),
                    long: Some("tag".to_owned()),
                    required: false,
                },
            ]
        );
        assert!(schema.commands[1].arguments.is_empty());
        assert!(schema.commands[2].arguments.is_empty());
    }
}
