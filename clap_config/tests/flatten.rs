//! Tests for `#[clap(flatten)]` / `#[command(flatten)]` fields.

use clap::Args;
use clap::CommandFactory;
use clap::Parser;
use clap_config::ClapConfig;
use color_eyre::Result;
use pretty_assertions::assert_eq;

const FROM_DEFAULT: &str = "from-default";
const FROM_ARG: &str = "from-arg";
const FROM_CONFIG: &str = "from-config";
const FROM_PREFERRED: &str = "from-preferred";
const FROM_FALLBACK: &str = "from-fallback";

/// Shared args used in multiple places, in a module to check path-qualified types work.
mod shared {
    use super::FROM_DEFAULT;
    use clap::Args;
    use clap_config::ClapConfig;

    #[derive(ClapConfig, Args, Debug, Clone, PartialEq)]
    pub struct SharedOptions {
        #[clap(long, default_value = FROM_DEFAULT)]
        pub shared_flag: String,

        #[clap(long)]
        pub shared_opt: Option<String>,

        #[clap(long)]
        pub shared_list: Vec<String>,

        #[command(flatten)]
        pub nested: super::NestedOptions,
    }
}

/// A second level of flattening.
#[derive(ClapConfig, Args, Debug, Clone, PartialEq)]
pub struct NestedOptions {
    #[clap(long, default_value = FROM_DEFAULT)]
    nested_flag: String,
}

#[derive(ClapConfig, Parser, Debug, PartialEq)]
pub struct Opts {
    #[clap(long, default_value = FROM_DEFAULT)]
    top_flag: String,

    #[clap(subcommand)]
    cmd: SubCommand,
}

#[derive(ClapConfig, Parser, Debug, Clone, PartialEq)]
pub enum SubCommand {
    SubcommandA(SubcommandAOptions),
    SubcommandB(SubcommandBOptions),
}

#[derive(ClapConfig, Parser, Debug, Clone, PartialEq)]
pub struct SubcommandAOptions {
    #[clap(long, default_value = FROM_DEFAULT)]
    flag_a: String,

    #[clap(flatten)]
    shared: shared::SharedOptions,
}

#[derive(ClapConfig, Parser, Debug, Clone, PartialEq)]
pub struct SubcommandBOptions {
    #[clap(flatten)]
    shared: shared::SharedOptions,
}

fn shared(
    shared_flag: &str,
    shared_opt: Option<&str>,
    shared_list: &[&str],
    nested_flag: &str,
) -> shared::SharedOptions {
    shared::SharedOptions {
        shared_flag: shared_flag.to_owned(),
        shared_opt: shared_opt.map(ToOwned::to_owned),
        shared_list: shared_list.iter().map(|s| (*s).to_owned()).collect(),
        nested: NestedOptions {
            nested_flag: nested_flag.to_owned(),
        },
    }
}

fn parse(args: &[&str], config: Option<OptsConfig>) -> Opts {
    let matches = <Opts as CommandFactory>::command().get_matches_from(args);
    Opts::from_merged(matches, config)
}

/// Flattened fields are flat in the config too, matching the CLI.
fn config() -> Result<OptsConfig> {
    Ok(serde_yaml::from_str(&format!(
        "
top_flag: {FROM_CONFIG}
subcommand_a:
  flag_a: {FROM_CONFIG}
  shared_flag: {FROM_CONFIG}
  shared_opt: {FROM_CONFIG}
  shared_list: [{FROM_CONFIG}]
  nested_flag: {FROM_CONFIG}
subcommand_b:
  shared_flag: {FROM_CONFIG}
"
    ))?)
}

#[test]
fn test_flatten_defaults() {
    assert_eq!(
        parse(&["app", "subcommand-a"], None),
        Opts {
            top_flag: FROM_DEFAULT.to_owned(),
            cmd: SubCommand::SubcommandA(SubcommandAOptions {
                flag_a: FROM_DEFAULT.to_owned(),
                shared: shared(FROM_DEFAULT, None, &[], FROM_DEFAULT),
            }),
        }
    );
}

#[test]
fn test_flatten_config_overrides_defaults() -> Result<()> {
    assert_eq!(
        parse(&["app", "subcommand-a"], Some(config()?)),
        Opts {
            top_flag: FROM_CONFIG.to_owned(),
            cmd: SubCommand::SubcommandA(SubcommandAOptions {
                flag_a: FROM_CONFIG.to_owned(),
                shared: shared(FROM_CONFIG, Some(FROM_CONFIG), &[FROM_CONFIG], FROM_CONFIG),
            }),
        }
    );

    // The same shared options in a different subcommand use that subcommand's config.
    assert_eq!(
        parse(&["app", "subcommand-b"], Some(config()?)),
        Opts {
            top_flag: FROM_CONFIG.to_owned(),
            cmd: SubCommand::SubcommandB(SubcommandBOptions {
                shared: shared(FROM_CONFIG, None, &[], FROM_DEFAULT),
            }),
        }
    );
    Ok(())
}

#[test]
fn test_flatten_args_override_config() -> Result<()> {
    assert_eq!(
        parse(
            &[
                "app",
                "subcommand-a",
                "--shared-flag",
                FROM_ARG,
                "--shared-opt",
                FROM_ARG,
                "--shared-list",
                FROM_ARG,
                "--nested-flag",
                FROM_ARG,
            ],
            Some(config()?)
        ),
        Opts {
            top_flag: FROM_CONFIG.to_owned(),
            cmd: SubCommand::SubcommandA(SubcommandAOptions {
                flag_a: FROM_CONFIG.to_owned(),
                shared: shared(FROM_ARG, Some(FROM_ARG), &[FROM_ARG], FROM_ARG),
            }),
        }
    );
    Ok(())
}

#[test]
fn test_flatten_config_merge() -> Result<()> {
    let preferred: OptsConfig = serde_yaml::from_str(&format!(
        "
subcommand_a:
  shared_flag: {FROM_PREFERRED}
"
    ))?;
    let fallback: OptsConfig = serde_yaml::from_str(&format!(
        "
subcommand_a:
  shared_flag: {FROM_FALLBACK}
  nested_flag: {FROM_FALLBACK}
"
    ))?;

    assert_eq!(
        parse(&["app", "subcommand-a"], Some(preferred.merge(fallback))),
        Opts {
            top_flag: FROM_DEFAULT.to_owned(),
            cmd: SubCommand::SubcommandA(SubcommandAOptions {
                flag_a: FROM_DEFAULT.to_owned(),
                shared: shared(FROM_PREFERRED, None, &[], FROM_FALLBACK),
            }),
        }
    );
    Ok(())
}

/// Flattened configs serialize flat, and unset values are skipped.
#[test]
fn test_flatten_config_serialize() -> Result<()> {
    let config: SubcommandAOptionsConfig = serde_yaml::from_str(&format!(
        "
shared_flag: {FROM_CONFIG}
nested_flag: {FROM_CONFIG}
"
    ))?;
    assert_eq!(
        serde_json::to_string(&config)?,
        format!(r#"{{"shared_flag":"{FROM_CONFIG}","nested_flag":"{FROM_CONFIG}"}}"#)
    );
    Ok(())
}

/// A flattened `Args` struct can also be used standalone with `from_merged()`.
#[test]
fn test_flatten_struct_standalone() {
    #[derive(Parser, Debug)]
    struct Wrapper {
        #[clap(flatten)]
        nested: NestedOptions,
    }
    let matches = <Wrapper as CommandFactory>::command().get_matches_from(["app"]);
    let nested = NestedOptions::from_merged(
        matches,
        Some(NestedOptionsConfig {
            nested_flag: Some(FROM_CONFIG.to_owned()),
        }),
    );
    assert_eq!(nested.nested_flag, FROM_CONFIG);
    // Check `Args` is implemented as expected.
    let _ = <NestedOptions as Args>::augment_args(clap::Command::new("check"));
}
