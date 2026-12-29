use clap::Command;
use clap_complete::{Generator, Shell, generate};
use std::io::Write;

#[derive(Clone, Copy, Debug, Eq, PartialEq, clap::ValueEnum)]
pub enum CompletionShell {
    Bash,
    Zsh,
    Fish,
    Nushell,
    PowerShell,
}

pub fn generate_completions(
    command: &mut Command,
    shell: CompletionShell,
    output: &mut impl Write,
) {
    match shell {
        CompletionShell::Bash => {
            generate(Shell::Bash, command, command.get_name().to_owned(), output)
        }
        CompletionShell::Zsh => {
            generate(Shell::Zsh, command, command.get_name().to_owned(), output)
        }
        CompletionShell::Fish => {
            generate(Shell::Fish, command, command.get_name().to_owned(), output)
        }
        CompletionShell::PowerShell => generate(
            Shell::PowerShell,
            command,
            command.get_name().to_owned(),
            output,
        ),
        CompletionShell::Nushell => {
            command.set_bin_name(command.get_name().to_owned());
            let root_name = command.get_name().to_owned();
            for subcommand in command.get_subcommands_mut() {
                subcommand.set_bin_name(format!("{root_name} {}", subcommand.get_name()));
            }
            command.build();
            clap_complete_nushell::Nushell.generate(command, output);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generates_each_supported_shell() {
        for shell in [
            CompletionShell::Bash,
            CompletionShell::Zsh,
            CompletionShell::Fish,
            CompletionShell::Nushell,
            CompletionShell::PowerShell,
        ] {
            let mut command = Command::new("demo").subcommand(Command::new("run"));
            let mut output = Vec::new();
            generate_completions(&mut command, shell, &mut output);
            assert!(!output.is_empty());
        }
    }
}
