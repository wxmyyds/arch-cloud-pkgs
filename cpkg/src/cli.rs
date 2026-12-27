use super::{CLOUD_REPOSITORY, i18n, set_color, stdout_is_tty, valid_package_name};
use anyhow::{Context, Result, bail, ensure};
use std::ffi::OsString;

#[derive(Debug)]
pub(super) enum PacmanAction {
    Help,
    Version,
    List(Vec<String>, bool),
    Info(Vec<String>),
    Search(Vec<String>, bool),
    Check(Vec<String>, bool),
    Transaction {
        targets: Vec<(String, Option<String>)>,
        sysupgrade: bool,
        args: Vec<OsString>,
    },
}

// getopt diagnostics have a program name, not pacman's colored log prefix.
#[derive(Debug)]
pub(super) struct OptionError(String);

impl std::fmt::Display for OptionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cpkg: {}", self.0)
    }
}

impl std::error::Error for OptionError {}

#[derive(Default)]
struct Options<'a> {
    flags: Vec<(&'a str, Option<&'a str>)>,
    targets: Vec<String>,
}

impl Options<'_> {
    fn has(&self, flag: &str) -> bool {
        self.flags.iter().any(|&(name, _)| name == flag)
    }
}

fn short_option(flag: char) -> Result<&'static str> {
    Ok(match flag {
        'D' => "--database", 'F' => "--files", 'Q' => "--query", 'R' => "--remove",
        'S' => "--sync", 'T' => "--deptest", 'U' => "--upgrade", 'V' => "--version",
        'h' => "--help", 'b' => "--dbpath", 'r' => "--root", 'i' => "--info",
        'l' => "--list", 'q' => "--quiet", 's' => "--search", 'y' => "--refresh",
        'p' => "--print", 'w' => "--downloadonly", 'd' => "--nodeps", 'v' => "--verbose",
        'u' => "-u", // --upgrades in query mode and --sysupgrade in sync mode
        'c' => "-c", 'e' => "-e", 'f' => "-f", 'g' => "-g", 'k' => "-k", 'm' => "-m",
        'n' => "-n", 'o' => "-o", 't' => "-t", 'x' => "-x",
        _ => return Err(OptionError(tr!(UnknownShortOption, option = flag)).into()),
    })
}

fn parse_options(args: &[OsString]) -> Result<Options<'_>> {
    let mut parsed = Options::default();
    let mut args = args.iter().map(|arg| arg.to_str().context(tr!(InvalidUtf8PackageName)));
    while let Some(raw) = args.next() {
        let raw = raw?;
        if raw == "--" {
            for target in args {
                parsed.targets.push(target?.to_owned());
            }
            break;
        }
        if raw.starts_with("--") {
            let (name, attached) = raw.split_once('=').map_or((raw, None), |(key, value)| (key, Some(value)));
            let value = match name {
                "--arch" | "--ask" | "--assume-installed" | "--cachedir" | "--color" | "--config"
                | "--dbpath" | "--gpgdir" | "--hookdir" | "--ignore" | "--ignoregroup" | "--logfile"
                | "--overwrite" | "--print-format" | "--root" | "--sysroot" => Some(match attached {
                    Some(value) => value,
                    None => args.next().transpose()?.ok_or_else(|| OptionError(tr!(OptionRequiresArgumentLong, option = name)))?,
                }),
                "--debug" => attached,
                "--database" | "--files" | "--query" | "--remove" | "--sync" | "--deptest" | "--upgrade"
                | "--help" | "--version" | "--info" | "--list" | "--quiet" | "--search" | "--refresh"
                | "--upgrades" | "--sysupgrade" | "--print" | "--downloadonly" | "--nodeps" | "--verbose"
                | "--noconfirm" | "--confirm" | "--asdeps" | "--asexplicit" | "--needed" | "--noprogressbar"
                | "--noscriptlet" | "--dbonly" | "--disable-download-timeout" | "--disable-sandbox" => {
                    if attached.is_some() {
                        return Err(OptionError(tr!(OptionDoesNotAllowArgument, option = name)).into());
                    }
                    None
                }
                _ => return Err(OptionError(tr!(UnrecognizedOption, option = raw)).into()),
            };
            parsed.flags.push((name, value));
        } else if raw.starts_with('-') && raw != "-" {
            let mut chars = raw[1..].chars();
            while let Some(flag) = chars.next() {
                let name = short_option(flag)?;
                if matches!(flag, 'b' | 'r') {
                    let value = if chars.as_str().is_empty() {
                        args.next().transpose()?.ok_or_else(|| OptionError(tr!(OptionRequiresArgumentShort, option = flag)))?
                    } else {
                        chars.as_str()
                    };
                    parsed.flags.push((name, Some(value)));
                    break;
                }
                parsed.flags.push((name, None));
            }
        } else {
            parsed.targets.push(raw.to_owned());
        }
    }
    Ok(parsed)
}

fn parse_package_target(target: &str) -> Result<(String, Option<String>)> {
    let package = match target.split_once('/') {
        Some((repo, name)) => {
            ensure!(repo == CLOUD_REPOSITORY, "{}", tr!(DatabaseNotFound, repository = repo));
            name
        }
        None => target,
    };
    let (name, version) = match package.split_once('=') {
        Some((name, version)) => {
            ensure!(!version.is_empty(), "{}", tr!(InstallVersionEmpty, target = target));
            (name, Some(version.to_owned()))
        }
        None => (package, None),
    };
    ensure!(valid_package_name(name), "{}", tr!(TargetNotFound, target = target));
    Ok((name.to_owned(), version))
}

pub(super) fn pacman_action(args: &[OsString]) -> Result<PacmanAction> {
    let options = parse_options(args)?;
    let mut operations = options.flags.iter().filter_map(|&(name, _)| match name {
        "--database" | "--files" | "--query" | "--remove" | "--sync" | "--deptest" | "--upgrade" => Some(name),
        _ => None,
    });
    let operation = operations.next();
    ensure!(operations.next().is_none(), "{}", tr!(OnlyOneOperation));
    if options.has("--help") { return Ok(PacmanAction::Help); }
    if options.has("--version") { return Ok(PacmanAction::Version); }

    let mut forwarded = Vec::new();
    for &(name, value) in &options.flags {
        match (name, value) {
            ("--color", Some(value)) => set_color(match value {
                "always" => true,
                "never" => false,
                "auto" => stdout_is_tty(),
                _ => bail!("{}", tr!(InvalidArgument, value = value, option = name)),
            }),
            ("--debug", Some(value)) if !matches!(value, "1" | "2") => bail!("{}", tr!(InvalidDebugLevel, value = value)),
            ("--ask", Some(value)) if value.parse::<u32>().is_err() => bail!("{}", tr!(InvalidAskLevel, value = value)),
            ("--upgrades", _) if operation != Some("--query") => bail!("{}", tr!(InvalidOption, option = name)),
            ("--sysupgrade" | "--refresh", _) if operation != Some("--sync") => bail!("{}", tr!(InvalidOption, option = name)),
            ("--query" | "--sync" | "--info" | "--list" | "--search" | "--quiet" | "--refresh" | "--sysupgrade" | "--upgrades" | "-u", _) => continue,
            ("-c" | "-e" | "-f" | "-g" | "-k" | "-m" | "-n" | "-o" | "-t" | "-x", _) if operation == Some("--sync") => bail!("{}", tr!(InvalidOption, option = name)),
            _ => {}
        }
        // Keep option operands attached. For example, a path named --noconfirm
        // must never change the confirmation policy of either transaction.
        forwarded.push(match value {
            Some(value) => OsString::from(format!("{name}={value}")),
            None => OsString::from(name),
        });
    }
    if stdout_is_tty() && !options.has("--color") && matches!(operation, Some("--sync" | "--query")) {
        set_color(!super::pacman_config("Color", &forwarded)?.is_empty());
    }
    let quiet = options.has("--quiet");
    match operation {
        None => bail!("{}", tr!(NoOperationSpecified)),
        Some("--query") if options.has("-u") || options.has("--upgrades") => {
            return Ok(PacmanAction::Check(options.targets, quiet));
        }
        Some("--sync") => {}
        _ => bail!("{}", tr!(LocalOperationUnsupported)),
    }
    if options.has("--asdeps") && options.has("--asexplicit") {
        bail!("{}", tr!(InvalidOptionPair, first = "--asdeps", second = "--asexplicit"));
    }
    let sysupgrade = options.has("-u") || options.has("--sysupgrade");
    let mut modes = ["--info", "--search", "--list", "--sysupgrade", "--downloadonly"].into_iter()
        .filter(|&name| options.has(name) || (name == "--sysupgrade" && sysupgrade));
    let mode = modes.next();
    if let (Some(first), Some(second)) = (mode, modes.next())
        && !matches!(first, "--sysupgrade")
    {
        bail!("{}", tr!(InvalidOptionPair, first = first, second = second));
    }
    Ok(match mode {
        Some("--list") => PacmanAction::List(options.targets, quiet),
        Some("--info") => PacmanAction::Info(options.targets),
        Some("--search") => PacmanAction::Search(options.targets, quiet),
        _ => {
            ensure!(sysupgrade || !options.targets.is_empty(), "{}", tr!(NoTargets));
            let targets = options.targets.iter().map(|target| parse_package_target(target)).collect::<Result<_>>()?;
            PacmanAction::Transaction { targets, sysupgrade, args: forwarded }
        }
    })
}
