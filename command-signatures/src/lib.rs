#[cfg(feature = "embed-signatures")]
mod assets;
mod generators;
pub mod overrides;
pub mod powershell_autogenerator;

pub use generators::dynamic_command_signature_data;

#[cfg(feature = "embed-signatures")]
use assets::Assets;
pub use warp_completion_metadata::*;

#[cfg(feature = "embed-signatures")]
pub fn signature_by_name(name: impl AsRef<str>) -> Option<Signature> {
    let file_path = format!("{}.json", name.as_ref());
    Assets::get(&file_path).and_then(|embedded_file| {
        let json_content = std::str::from_utf8(&embedded_file.data).ok()?;
        let fig_command: warp_completion_metadata::fig_types::Command =
            serde_json::from_str(json_content).ok()?;
        let signatures: Vec<Signature> = fig_command.into();
        debug_assert!(
            signatures.len() <= 1,
            "Tried to fetch a signature by name for a signature that has multiple names"
        );
        signatures.into_iter().next()
    })
}

/// On web, we don't embed command signatures into the binary. All requests for a command signature return
/// None. In the future, we would like to investigate lazy loading this data.
#[cfg(not(feature = "embed-signatures"))]
pub fn signature_by_name(_name: impl AsRef<str>) -> Option<Signature> {
    None
}

#[cfg(feature = "embed-signatures")]
pub fn commands() -> Vec<Signature> {
    use itertools::Itertools;
    use rayon::prelude::*;

    Assets::iter()
        .collect_vec()
        .into_par_iter()
        .map(|path| Assets::get(&path))
        .filter_map(|embedded_file| {
            let embedded_data = embedded_file?.data;
            let json_content = std::str::from_utf8(&embedded_data).ok()?;
            let fig_command: warp_completion_metadata::fig_types::Command =
                serde_json::from_str(json_content).ok()?;
            Some(Vec::from(fig_command))
        })
        .flatten()
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use itertools::Itertools;

    use crate::assets::all_signature_names;

    use super::*;

    fn get_generator_names_from_argument(arg: &Argument) -> Vec<&str> {
        let mut names = vec![];
        for arg_type in &arg.argument_types {
            if let ArgumentType::Generator(GeneratorName(name)) = arg_type {
                names.push(name.as_str());
            }
        }
        names
    }

    fn get_generator_names_from_option(opt: &Opt) -> Vec<&str> {
        opt.arguments()
            .iter()
            .flat_map(get_generator_names_from_argument)
            .collect_vec()
    }

    fn get_generator_names_from_signature(signature: &Signature) -> Vec<(&str, &str)> {
        std::iter::repeat(signature.name.as_str())
            .zip(
                // Combine generator names from arguments...
                signature
                    .arguments()
                    .iter()
                    .flat_map(get_generator_names_from_argument)
                    // generator names from options...
                    .chain(
                        signature
                            .options()
                            .iter()
                            .flat_map(get_generator_names_from_option),
                    )
                    // and generator names from subcommands.
                    .chain(
                        signature
                            .subcommands()
                            .iter()
                            .flat_map(get_generator_names_from_signature)
                            .map(|(_signature_name, generator_name)| generator_name),
                    ),
            )
            .collect_vec()
    }

    /// Verify that all generators referenced by command signatures are actually defined.
    #[test]
    fn all_referenced_generators_exist() {
        let generators = generators::dynamic_command_signature_data();
        let generator_names = generators
            .values()
            .flat_map(|dynamic_data| dynamic_data.generators().keys().map(|g| g.0.as_str()))
            .collect::<HashSet<_>>();
        assert!(
            !generator_names.is_empty(),
            "The bundled command signatures should reference at least one generator"
        );
        for signature in commands() {
            for (signature_name, generator_name) in get_generator_names_from_signature(&signature) {
                assert!(generator_names.contains(generator_name), "Did not find generator with name {generator_name} (from signature {signature_name})");
            }
        }
    }

    #[test]
    fn all_referenced_alias_generators_exist() {
        let generators = generators::dynamic_command_signature_data();
        let alias_generator_names = generators
            .values()
            .flat_map(|dynamic_data| dynamic_data.aliases().keys().map(|g| g.0.as_str()))
            .collect::<HashSet<_>>();
        assert!(
            !alias_generator_names.is_empty(),
            "The bundled command signatures should reference at least one alias generator"
        );
        for signature in commands() {
            if let Some(alias_generator_name) = signature.alias_generator {
                assert!(
                    alias_generator_names.contains(alias_generator_name.0.as_str()),
                    "Did not find generator with name {alias_generator_name} (from signature {})",
                    signature.name
                );
            }
        }
    }

    /// Verify that all command signatures are well-formed JSON and valid for our deserialization
    /// schema.
    #[test]
    fn all_command_specs_succeed_deserialization() {
        for name in all_signature_names() {
            signature_by_name(name).unwrap_or_else(|| panic!("{} failed to deserialize", name));
        }
    }

    /// Option names that are already defined by more than one option entry within the same
    /// command or subcommand. Each line is `<command path> <option name>`, where the path joins
    /// the command and subcommand names with `/`.
    ///
    /// This baseline only shrinks: new duplicates fail `no_new_duplicate_option_names`, and
    /// entries that are fixed must be deleted so they cannot come back.
    const DUPLICATE_OPTION_BASELINE: &str = include_str!("duplicate_option_baseline.txt");

    fn collect_duplicate_option_names(signature: &Signature, path: &str, out: &mut Vec<String>) {
        let mut seen = HashSet::new();
        let mut reported = HashSet::new();
        for option in signature.options() {
            // A name repeated inside a single entry's alias list is not a cross-entry conflict.
            for name in option.names().unique() {
                if !seen.insert(name) && reported.insert(name) {
                    out.push(format!("{path} {name}"));
                }
            }
        }
        for subcommand in signature.subcommands() {
            let subcommand_path = format!("{path}/{}", subcommand.name());
            collect_duplicate_option_names(subcommand, &subcommand_path, out);
        }
    }

    fn duplicate_option_names(signature: &Signature) -> Vec<String> {
        let mut out = Vec::new();
        collect_duplicate_option_names(signature, signature.name(), &mut out);
        out
    }

    /// An option name may appear on only one option entry of a command or subcommand. Aliases
    /// such as `["-h", "--help"]` belong in a single entry's name list. Existing violations are
    /// listed in `duplicate_option_baseline.txt`.
    #[test]
    fn no_new_duplicate_option_names() {
        let baseline: HashSet<&str> = DUPLICATE_OPTION_BASELINE
            .lines()
            .filter(|line| !line.is_empty())
            .collect();

        let mut found = HashSet::new();
        let mut new_duplicates = Vec::new();
        for name in all_signature_names() {
            let signature =
                signature_by_name(name).unwrap_or_else(|| panic!("{name} failed to deserialize"));
            for duplicate in duplicate_option_names(&signature) {
                if !baseline.contains(duplicate.as_str()) {
                    new_duplicates.push(duplicate.clone());
                }
                found.insert(duplicate);
            }
        }

        new_duplicates.sort();
        assert!(
            new_duplicates.is_empty(),
            "These option names are defined by more than one option entry in the same command \
             (format: `<command path> <option name>`). Merge the entries, using a name array for \
             aliases, or remove the repeated name:\n{}",
            new_duplicates.join("\n")
        );

        let mut fixed = baseline
            .iter()
            .filter(|entry| !found.contains(**entry))
            .copied()
            .collect_vec();
        fixed.sort();
        assert!(
            fixed.is_empty(),
            "These duplicates are fixed. Delete them from duplicate_option_baseline.txt:\n{}",
            fixed.join("\n")
        );
    }

    #[test]
    fn duplicate_option_names_detects_repeats_and_ignores_aliases() {
        let option = |names: &[&str]| Opt {
            exact_string: names.iter().map(|name| name.to_string()).collect(),
            description: None,
            arguments: None,
            required: false,
            priority: Default::default(),
        };
        let command = |name: &str, options: Vec<Opt>, subcommands: Vec<Signature>| Signature {
            name: name.to_string(),
            alias_generator: None,
            description: None,
            arguments: None,
            subcommands: Some(subcommands),
            options: Some(options),
            priority: Default::default(),
            parser_directives: Default::default(),
        };

        // Aliases on one entry, the same short flag on a different command, and a name repeated
        // inside one entry's own alias list are all fine.
        let valid = command(
            "tool",
            vec![option(&["-h", "--help"]), option(&["-v", "-v"])],
            vec![command("sub", vec![option(&["-h"])], vec![])],
        );
        assert!(duplicate_option_names(&valid).is_empty());

        // The same name on two entries is reported once, for the command that defines it.
        let invalid = command(
            "tool",
            vec![option(&["-a"])],
            vec![command(
                "sub",
                vec![
                    option(&["-f", "--force"]),
                    option(&["--force"]),
                    option(&["--force"]),
                ],
                vec![],
            )],
        );
        assert_eq!(duplicate_option_names(&invalid), vec!["tool/sub --force"]);
    }

    /// Ensures no unquoted '\n' can be found.
    fn has_unsafe_newlines(str: &str) -> bool {
        let mut quote_char: Option<char> = None;
        let chars = str.chars().peekable();
        let mut is_escaped = false;

        for c in chars {
            match c {
                '\'' | '"' => {
                    if !is_escaped {
                        if quote_char.is_none() {
                            quote_char = Some(c);
                        } else if quote_char == Some(c) {
                            quote_char = None;
                        }
                    }
                }
                '\n' => {
                    if quote_char.is_none() && !is_escaped {
                        return true;
                    }
                }
                _ => {}
            }
            if c == '\\' {
                is_escaped = !is_escaped;
            } else {
                is_escaped = false;
            }
        }

        false
    }

    #[test]
    fn test_has_unsafe_newlines() {
        assert!(!has_unsafe_newlines("echo 'ahoy\nworld'"));
        assert!(has_unsafe_newlines("echo \\'bon voyage\nworld'"));
        assert!(!has_unsafe_newlines("echo \\\\'bon voyage\nworld'"));

        assert!(!has_unsafe_newlines("echo \"ciao\nworld\""));
        assert!(has_unsafe_newlines("echo \\\"danke\nworld\""));
        assert!(!has_unsafe_newlines("echo \\\\\"ello\nworld\""));

        assert!(!has_unsafe_newlines("echo \"fred's\nworld\""));
        assert!(!has_unsafe_newlines("echo 'george says \"\nworld\"'"));

        assert!(!has_unsafe_newlines("echo hello\\nworld"));
        assert!(has_unsafe_newlines("echo imagine\nworld"));
    }

    #[test]
    /// We want to send commands through TMUX control mode, and our current implementation
    /// only supports one-line commands. This may be a constraint we don't need to
    /// uphold in the future.
    fn all_command_specs_have_no_newlines() {
        let generators = generators::dynamic_command_signature_data();

        let token_test_cases = ["true", "hello world", "1", "1.0", "127.0.0.1", "\\n"];

        for (generator_name, completion_data) in generators {
            completion_data
                .generators()
                .values()
                .for_each(|generator| match &generator.process {
                    GeneratorProcess::CommandFromTokens(func) => {
                        token_test_cases.iter().for_each(|&tokens| {
                            let builder = func(&[tokens, " "], true, &[]);
                            let trailing_whitespace_result = builder.build(Shell::Posix);
                            assert!(
                                !has_unsafe_newlines(&trailing_whitespace_result),
                                "[has_trailing_whitespace: true] Tokens: `{}` - Generator `{}` has an unquoted newline in it: `{}`",
                                tokens,
                                generator_name,
                                trailing_whitespace_result
                            );
                            let command_builder = func(&[tokens], false, &[]);
                            let no_trailing_whitespace_result = command_builder.build(Shell::Posix);
                            assert!(
                                !has_unsafe_newlines(&no_trailing_whitespace_result),
                                "[has_trailing_whitespace: false] Tokens: `{}` - Generator `{}` has an unquoted newline in it: `{}`",
                                tokens,
                                generator_name,
                                no_trailing_whitespace_result
                            );
                        });
                    }
                    GeneratorProcess::ShellCommand(str) => {
                        let str = str.build(Shell::Posix);
                        assert!(
                            !has_unsafe_newlines(&str),
                            "Generator `{}` has an unquoted newline in it: `{}`",
                            generator_name,
                            str
                        );
                    }
                });
        }
    }
}
