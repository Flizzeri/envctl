//! The command line, as clap parses it. See `docs/cli.md`.

use clap::{Args, Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "envctl", version, about = "A sandbox for Claude Code")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Check an environment file and report every error and warning.
    Validate(ValidateArgs),
    /// Show what `apply` would do, and save it.
    Plan(PlanArgs),
    /// Make the environment match the saved plan.
    Apply(ApplyArgs),
    /// Start an applied environment.
    Up(NameArgs),
    /// Stop an environment.
    Down(NameArgs),
    /// Show the state of one environment, or of all.
    Status(StatusArgs),
}

impl Command {
    /// The subcommand's name, as typed.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Validate(_) => "validate",
            Self::Plan(_) => "plan",
            Self::Apply(_) => "apply",
            Self::Up(_) => "up",
            Self::Down(_) => "down",
            Self::Status(_) => "status",
        }
    }
}

#[derive(Debug, Args)]
pub struct ValidateArgs {
    /// An environment's name, or the path of a `.toml` file.
    pub target: String,
    /// Print one JSON document on stdout.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct PlanArgs {
    pub name: String,
    /// Print one JSON document on stdout.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ApplyArgs {
    pub name: String,
    /// Go on without asking (required without a terminal).
    #[arg(long)]
    pub yes: bool,
}

#[derive(Debug, Args)]
pub struct NameArgs {
    pub name: String,
}

#[derive(Debug, Args)]
pub struct StatusArgs {
    /// One environment; all of them when left out.
    pub name: Option<String>,
    /// Print one JSON document on stdout.
    #[arg(long)]
    pub json: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("envctl").chain(args.iter().copied()))
    }

    #[test]
    fn validate_takes_a_target_and_json() {
        let Command::Validate(a) = parse(&["validate", "proj", "--json"]).unwrap().command else {
            panic!("not validate");
        };
        assert_eq!(a.target, "proj");
        assert!(a.json);
        let Command::Validate(a) = parse(&["validate", "./p.toml"]).unwrap().command else {
            panic!("not validate");
        };
        assert!(!a.json);
    }

    #[test]
    fn the_other_commands_parse_their_arguments() {
        assert!(matches!(
            parse(&["plan", "p", "--json"]).unwrap().command,
            Command::Plan(PlanArgs { json: true, .. })
        ));
        assert!(matches!(
            parse(&["apply", "p", "--yes"]).unwrap().command,
            Command::Apply(ApplyArgs { yes: true, .. })
        ));
        assert!(matches!(
            parse(&["up", "p"]).unwrap().command,
            Command::Up(_)
        ));
        assert!(matches!(
            parse(&["down", "p"]).unwrap().command,
            Command::Down(_)
        ));
        assert!(matches!(
            parse(&["status"]).unwrap().command,
            Command::Status(StatusArgs { name: None, .. })
        ));
        assert!(matches!(
            parse(&["status", "p", "--json"]).unwrap().command,
            Command::Status(StatusArgs {
                name: Some(_),
                json: true
            })
        ));
    }

    #[test]
    fn usage_errors_are_exit_code_two() {
        for bad in [
            &[][..],
            &["validate"],
            &["plan"],
            &["bogus"],
            &["up", "a", "b"],
            &["validate", "p", "--yes"],
            &["apply", "p", "--json"],
        ] {
            let e = parse(bad).unwrap_err();
            assert_eq!(e.exit_code(), 2, "{bad:?}");
        }
    }
}
