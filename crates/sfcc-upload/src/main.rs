mod active;
mod checkout;
mod daemon;
mod errors;
mod githook;
mod guard;
mod handoff;
mod lock;
mod logging;
mod manifest;
mod ocapi;
mod problems;
mod push;
mod reconcile;
mod reload;
mod sandbox;
mod scan;
mod sync_status;
mod tail;
mod update;
mod watch;
mod webdav;

use active::Serving;
use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum, ValueHint};
use push::{Ctx, PushOptions, human_bytes};
use sfcc_core::config::{Config, Credentials};
use sfcc_core::ods::Operation;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use watch::WatchOptions;
use webdav::{Availability, Ready};

const DEFAULT_JOBS: usize = 4;

const EXAMPLES: &str = "\
Examples:
  sfcc-upload push                       upload what changed since the last sync
  sfcc-upload push --full                start over: replace every cartridge on the sandbox
  sfcc-upload start                      watch in the background, surviving the editor
  sfcc-upload activity                   what the background watcher has been doing
  sfcc-upload logger                     follow the sandbox log, where server errors land
  sfcc-upload sandbox start              start the on-demand sandbox when ODS stopped it
  sfcc-upload self-update                replace every tool here with the latest release's
  sfcc-upload push --cartridge int_analytics --code-version test1

Configuration comes from the nearest dw.json (hostname, credentials, code-version,
cartridge list). Run `sfcc-upload doctor` when something does not add up.";

#[derive(Parser)]
#[command(
    name = "sfcc-upload",
    version,
    about = "Upload SFCC cartridges to a sandbox over WebDAV, from any editor",
    after_help = EXAMPLES
)]
struct Cli {
    /// Path to dw.json (default: the nearest one, searching upwards)
    #[arg(long, short = 'c', global = true, value_name = "PATH", value_hint = ValueHint::FilePath)]
    config: Option<PathBuf>,

    /// Code version to target, overriding the one in dw.json
    #[arg(long, global = true, value_name = "NAME")]
    code_version: Option<String>,

    /// Parallel uploads
    #[arg(long, short = 'j', global = true, value_name = "N")]
    jobs: Option<usize>,

    /// Restrict the sync to these cartridges, ignoring the list in dw.json
    #[arg(long, global = true, value_name = "NAME")]
    cartridge: Vec<String>,

    /// Allow writing to an instance that is not a developer sandbox (never staging or production)
    #[arg(long, global = true)]
    allow_shared_instance: bool,

    /// Colour the output: auto, always, never
    #[arg(
        long,
        global = true,
        value_name = "WHEN",
        default_value = "auto",
        value_parser = ["auto", "always", "never"]
    )]
    color: String,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Upload everything that changed since the last sync
    #[command(long_about = "Upload everything that changed since the last sync.\n\n\
        Changes are detected against a local manifest (size, mtime and content hash), and \
        sent as batched archives expanded on the sandbox. Files deleted locally are deleted \
        remotely. The sandbox is probed first and waited for if it is asleep.")]
    Push(PushArgs),
    /// Resolve files the watcher is holding: overwrite them, or keep the sandbox copy
    #[command(
        long_about = "Resolve files the running watcher is holding because another writer \
        changed them on the sandbox.\n\nBy default it overwrites each given path with this \
        checkout's version; `--keep` instead stops holding them and leaves the sandbox copy. \
        The paths are as the watcher lists them, relative to the cartridges folder. Meant for \
        sfcc-tui's conflicts panel, but usable on its own while a watcher runs."
    )]
    Resolve(ResolveArgs),
    /// Upload on every save, staying in the foreground
    #[command(
        long_about = "Upload on every save, staying in the foreground until Ctrl-C.\n\n\
        Runs a push first, then uploads saves, deletions and renames as they happen. While \
        the sandbox is unreachable the changes are queued and flushed on recovery."
    )]
    Watch(WatchArgs),
    /// Run the watcher detached, so closing the editor does not stop it
    #[command(
        long_about = "Run the watcher detached, so closing the editor or terminal does \
        not stop it.\n\nOne watcher per sandbox and code version. Follow it with `activity -f`, \
        check it with `status`, end it with `stop`."
    )]
    Start(WatchArgs),
    /// Stop the detached watcher - from anywhere, when only one is running
    #[command(
        long_about = "Stop the detached watcher.\n\nInside a project, it stops that project's \
        watcher. Anywhere else - no dw.json around - it stops the one watcher running, \
        whichever project started it; with several running it lists them, and `--all` stops \
        every one."
    )]
    Stop(StopArgs),
    /// Show the watcher, the sandbox and the local sync state
    Status,
    /// Show what the background watcher has been doing
    Activity(LogsArgs),
    /// Check dw.json, connectivity, credentials and code version
    Doctor,
    /// Delete the cartridges of the code version on the sandbox
    #[command(
        long_about = "Delete the cartridges of the code version on the sandbox and reset \
        the local manifest.\n\nOnly the cartridges of this project are removed, not the whole \
        code version. Asks for confirmation unless -y is given."
    )]
    Clean(CleanArgs),
    /// List the code versions present on the sandbox
    Versions,
    /// List what the code version holds on the sandbox
    Ls(LsArgs),
    /// Follow the sandbox log, where server-side errors show up
    #[command(long_about = "Follow the sandbox log over WebDAV.\n\n\
        Controller, hook and ISML failures never surface at upload time - they happen when the \
        page runs, and only the sandbox log records them. Today's files of the chosen levels are \
        followed from the end, and stack frames are printed as local paths the terminal can open.")]
    Logger(TailArgs),
    /// Report what the sandbox logged since you marked it
    #[command(long_about = "Report what the sandbox logged since you marked it.\n\n\
        `--mark` records how long today's log files are; reproduce whatever you are testing, \
        then run it again with no arguments to see only what your change produced. Repeats of \
        one failure collapse into a single block with a count. Exits 1 when there is something \
        new, so it chains: `sfcc-upload errors --mark && npm test && sfcc-upload errors`.")]
    Errors(ErrorsArgs),
    /// Make the code version the active one, through the Data API
    #[command(long_about = "Make a code version the active one on the sandbox.\n\n\
        WebDAV cannot do this, so it goes through the OCAPI Data API and needs an API client in \
        dw.json whose OCAPI Data settings include /code_versions.")]
    Activate(ActivateArgs),
    /// Show the on-demand sandbox's state, or start, stop or restart it
    #[command(
        long_about = "Show the state of the on-demand sandbox dw.json points at, or \
        start, stop or restart it, through the Sandbox API (ODS).\n\nOnly that sandbox: never \
        the realm's others, and never create or delete. It needs the API client of dw.json to \
        have the Sandbox API User role on the realm in Account Manager. Starting a sandbox \
        spends realm credits for as long as it runs."
    )]
    Sandbox(SandboxArgs),
    /// Install a git hook that pushes after a branch switch
    #[command(
        long_about = "Install a post-checkout git hook that runs `sfcc-upload push`.\n\n\
        A branch switch changes files behind the watcher's back if it is not running; the hook \
        makes the sandbox follow the branch. It costs nothing when nothing changed."
    )]
    InstallHook(InstallHookArgs),
    /// Delete a path inside the code version on the sandbox
    #[command(
        long_about = "Delete one path inside the code version on the sandbox.\n\n\
        For files or folders left behind that no longer exist locally. The local tree is never \
        touched, and the path is dropped from the manifest so the next push re-uploads it if it \
        is still there."
    )]
    Rm(RmArgs),
    /// Print the shell completion script: bash, zsh, fish, powershell or elvish
    #[command(
        long_about = "Print the shell completion script for SHELL on stdout.\n\n\
        Git Bash, bash with bash-completion and fish need nothing: every run of sfcc-upload \
        keeps the script where they look. For zsh, add `eval \"$(sfcc-upload completions zsh)\"` \
        to ~/.zshrc; for PowerShell, this to the $PROFILE:\n\n\
        \x20 sfcc-upload completions powershell | Out-String | Invoke-Expression"
    )]
    Completions(CompletionsArgs),
    /// Replace sfcc-upload, and the tools installed next to it, with the latest release's
    #[command(
        long_about = "Replace sfcc-upload, and every tool of the release installed in the \
        same folder (log-diff, sfcc-tui, isml-lsp, sfcc-dap), with the latest release's.\n\n\
        What is already running keeps the old version until it restarts. Every other command \
        says when a newer release is out, asking GitHub at most once a day."
    )]
    SelfUpdate(SelfUpdateArgs),
}

#[derive(Args)]
struct SelfUpdateArgs {
    /// Only say whether a newer release is out
    #[arg(long)]
    check: bool,
    /// Replace them even when they are the latest, or were built from source
    #[arg(long)]
    force: bool,
}

#[derive(Args)]
struct StopArgs {
    /// Every watcher running, whichever project started it
    #[arg(long)]
    all: bool,
}

#[derive(Args)]
struct CompletionsArgs {
    /// The shell to complete for
    #[arg(value_name = "SHELL")]
    shell: clap_complete::Shell,
}

#[derive(Args)]
struct LsArgs {
    /// Path inside the code version (default: its root)
    #[arg(value_name = "PATH")]
    path: Option<String>,
}

#[derive(Args)]
struct TailArgs {
    /// Log levels to follow, comma separated, or "all"
    #[arg(long, value_name = "LIST", default_value = tail::DEFAULT_LEVELS)]
    level: String,
    /// Lines of history to print on start
    #[arg(long, short = 'n', value_name = "N", default_value_t = 0)]
    lines: usize,
    /// Seconds between polls
    #[arg(long, value_name = "SECONDS", default_value_t = 3)]
    interval: u64,
}

#[derive(Args)]
struct ErrorsArgs {
    /// Record the current end of the log instead of reporting
    #[arg(long)]
    mark: bool,
    /// Log levels to look at, comma separated, or "all"
    #[arg(long, value_name = "LIST", default_value = tail::DEFAULT_LEVELS)]
    level: String,
}

#[derive(Args)]
struct RmArgs {
    /// Path inside the code version, e.g. app_common_ui/cartridge/leftovers
    #[arg(value_name = "PATH")]
    path: String,
    /// Do not ask for confirmation
    #[arg(long, short = 'y')]
    yes: bool,
}

#[derive(Args)]
struct PushArgs {
    /// Ignore the local state and re-upload every cartridge from scratch
    #[arg(long)]
    full: bool,
    /// Verify every file against the sandbox, not just whole cartridge folders (slower)
    #[arg(long)]
    deep: bool,
    /// List what would be uploaded without touching the sandbox
    #[arg(long)]
    dry_run: bool,
    /// Replace files someone else changed on the sandbox without asking
    #[arg(long)]
    overwrite: bool,
    /// Make the code version active once the upload finishes
    #[arg(long)]
    activate: bool,
    /// Hand the push to the running watcher without waiting; with none, give up at once when
    /// the sandbox does not answer
    #[arg(long)]
    no_wait: bool,
    /// Upload from this checkout although another one last uploaded to the code version
    #[arg(long)]
    take_over: bool,
}

#[derive(Args)]
struct ResolveArgs {
    /// Held file paths, as the watcher lists them (relative to the cartridges folder)
    #[arg(value_name = "PATH", required = true)]
    paths: Vec<String>,
    /// Stop holding them without uploading: keep the sandbox copy
    #[arg(long)]
    keep: bool,
}

#[derive(Args)]
struct ActivateArgs {
    /// Code version to activate (default: the one being synced)
    #[arg(value_name = "NAME")]
    name: Option<String>,
}

#[derive(Args)]
struct SandboxArgs {
    /// What to do with the sandbox
    #[arg(value_enum, default_value_t = SandboxAction::Status)]
    action: SandboxAction,
}

#[derive(Clone, Copy, ValueEnum)]
enum SandboxAction {
    Status,
    Start,
    Stop,
    Restart,
}

impl SandboxAction {
    fn operation(self) -> Option<Operation> {
        match self {
            SandboxAction::Status => None,
            SandboxAction::Start => Some(Operation::Start),
            SandboxAction::Stop => Some(Operation::Stop),
            SandboxAction::Restart => Some(Operation::Restart),
        }
    }
}

#[derive(Args)]
struct InstallHookArgs {
    /// Replace an existing post-checkout hook
    #[arg(long)]
    force: bool,
}

#[derive(Args)]
struct WatchArgs {
    /// Re-upload every cartridge before watching
    #[arg(long)]
    full: bool,
    /// Skip the upload that runs before watching
    #[arg(long)]
    no_initial_push: bool,
    /// Reload the storefront tabs of a Chrome started with --remote-debugging-port
    #[arg(long)]
    reload: bool,
    /// DevTools port to reload through
    #[arg(long, value_name = "PORT", default_value_t = 9222)]
    reload_port: u16,
    /// Print each upload's outcome as problem-matcher lines, for an editor task
    #[arg(long)]
    problems: bool,
}

impl WatchArgs {
    fn options(&self) -> WatchOptions {
        WatchOptions {
            initial_push: !self.no_initial_push,
            full: self.full,
            reload_port: self.reload.then_some(self.reload_port),
            problems: self.problems,
        }
    }
}

#[derive(Args)]
struct LogsArgs {
    /// Keep printing new lines as they arrive
    #[arg(long, short = 'f')]
    follow: bool,
    /// Lines of history to print
    #[arg(long, short = 'n', default_value_t = 40)]
    lines: usize,
}

#[derive(Args)]
struct CleanArgs {
    /// Do not ask for confirmation
    #[arg(long, short = 'y')]
    yes: bool,
    /// Delete the whole code version folder, not just its cartridges
    #[arg(long)]
    remove_version: bool,
}

#[tokio::main]
async fn main() {
    // Before parsing, which exits on --help and --version: any run counts.
    sfcc_core::completions::install::<Cli>("sfcc-upload", env!("CARGO_PKG_VERSION"));
    if let Err(error) = run(Cli::parse()).await {
        logging::error(format!("{error:#}"));
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<()> {
    // Before dw.json: completion is set up once, from anywhere.
    if let Command::Completions(args) = &cli.command {
        sfcc_core::completions::print::<Cli>(args.shell, "sfcc-upload");
        return Ok(());
    }
    logging::configure_color(&cli.color);
    if let Command::SelfUpdate(args) = &cli.command {
        return update::run(args.check, args.force).await;
    }
    update::notice().await;
    // A watcher is found by its pid file, so stopping one needs no dw.json.
    if let Command::Stop(args) = &cli.command {
        return stop(&cli, args.all);
    }
    let mut config = Config::load(cli.config.clone(), cli.code_version.clone())?;
    if !cli.cartridge.is_empty() {
        config.cartridge_filter = Some(cli.cartridge.clone());
    }
    let jobs = cli.jobs.unwrap_or(DEFAULT_JOBS).clamp(1, 16);

    let writes = matches!(
        cli.command,
        Command::Push(_)
            | Command::Resolve(_)
            | Command::Watch(_)
            | Command::Start(_)
            | Command::Clean(_)
            | Command::Rm(_)
            | Command::Activate(_)
    );
    if writes {
        config.ensure_writable(cli.allow_shared_instance)?;
    }

    match cli.command {
        Command::Push(args) => push_command(config, jobs, &args).await,
        Command::Resolve(args) => resolve_command(config, &args).await,
        Command::Watch(args) => {
            // A detached watcher runs `watch` too, under the pid it is recorded with.
            if let Some(pid) = daemon::running_pid(&config).filter(|pid| *pid != std::process::id())
            {
                bail!(
                    "a background watcher is already running for {} (pid {pid}) - `sfcc-upload stop` first",
                    config.code_version
                );
            }
            let options = args.options();
            watch::watch(Ctx::new(config, jobs)?, options).await
        }
        Command::Start(args) => {
            let spawn = daemon::SpawnArgs {
                watch: args.options(),
                jobs,
                cartridges: cli.cartridge.clone(),
                allow_shared_instance: cli.allow_shared_instance,
            };
            start_detached(&config, spawn)
        }
        // Handled above, before dw.json.
        Command::Stop(_) => Ok(()),
        Command::Status => report_status(config, jobs).await,
        Command::Activity(args) => print_logs(&config, &args),
        Command::Activate(args) => activate(&config, args.name).await,
        Command::Sandbox(args) => sandbox::run(&config, args.action.operation()).await,
        Command::InstallHook(args) => {
            let hook = githook::install(&config, args.force)?;
            logging::ok(format!("git hook installed at {}", hook.display()));
            Ok(())
        }
        Command::Doctor => diagnose(config, jobs).await,
        Command::Clean(args) => clean(config, jobs, args).await,
        Command::Versions => list_versions(config, jobs).await,
        Command::Ls(args) => list_remote(config, jobs, args.path).await,
        Command::Rm(args) => remove_remote(config, jobs, args).await,
        Command::Logger(args) => {
            let ctx = Ctx::new(config, jobs)?;
            let options = tail::TailOptions {
                levels: tail::parse_levels(&args.level),
                interval: Duration::from_secs(args.interval.max(1)),
                lines: args.lines,
            };
            tail::follow(&ctx, options).await
        }
        // Handled above, before dw.json.
        Command::Completions(_) | Command::SelfUpdate(_) => Ok(()),
        Command::Errors(args) => {
            let ctx = Ctx::new(config, jobs)?;
            let levels = tail::parse_levels(&args.level);
            if args.mark {
                return errors::mark(&ctx, &levels).await;
            }

            let options = errors::ReportOptions { levels };
            if errors::report(&ctx, options).await? {
                // New errors are the answer, not a failure: exit 1 without an Err, so it chains.
                std::process::exit(1);
            }
            Ok(())
        }
    }
}

async fn push_command(mut config: Config, jobs: usize, args: &PushArgs) -> Result<()> {
    let options = PushOptions {
        full: args.full,
        dry_run: args.dry_run,
        show_progress: true,
        overwrite: match args.overwrite {
            true => guard::Overwrite::Always,
            false => guard::Overwrite::Ask,
        },
        deep: args.deep,
    };
    if args.dry_run {
        push::push(&Ctx::new(config, jobs)?, options).await?;
        return Ok(());
    }

    let mut redirected = false;
    loop {
        match lock::take(&config, lock::Kind::Push).await? {
            Err(watcher)
                if checkout::same_folder(
                    Path::new(&watcher.cartridges),
                    &config.cartridges_dir,
                ) =>
            {
                hand_over(&config, &watcher, args).await?;
                break;
            }
            Err(watcher) => {
                let refusal = checkout::refusal(&config, &watcher.cartridges);
                config.code_version = redirect(&config, &refusal, redirected, false)?;
                redirected = true;
            }
            Ok(held) => {
                let ctx = Ctx::new(config.clone(), jobs)?;
                let mut manifest = manifest::Manifest::load(&ctx.manifest_path);
                if let Some(owner) = checkout::other(&config, &manifest)
                    && !args.take_over
                {
                    drop(held);
                    let refusal = checkout::refusal(&config, &owner);
                    config.code_version = redirect(&config, &refusal, redirected, true)?;
                    redirected = true;
                    continue;
                }
                if checkout::claim(&config, &mut manifest) {
                    manifest.save(&ctx.manifest_path)?;
                }
                if args.no_wait
                    && let Availability::Unavailable(reason) = ctx.dav.availability().await
                {
                    logging::warn(format!(
                        "sandbox unavailable ({reason}) - nothing uploaded; `sfcc-upload push` once it answers"
                    ));
                    return Ok(());
                }
                push::push_with(&ctx, &mut manifest, options).await?;
                drop(held);
                break;
            }
        }
    }

    if args.activate {
        return activate(&config, None).await;
    }
    match redirected {
        true => logging::info(format!(
            "{} is not the active code version - `sfcc-upload activate {}` makes the storefront run it",
            config.code_version, config.code_version
        )),
        false => active::ensure(&config).await,
    }
    Ok(())
}

async fn hand_over(config: &Config, watcher: &lock::Owner, args: &PushArgs) -> Result<()> {
    let mut overwrite = args.overwrite;
    loop {
        let request = handoff::submit_push(config, args.full, args.deep, overwrite)?;
        if args.no_wait {
            logging::info(format!(
                "handed to {}, which uploads it",
                watcher.describe()
            ));
            return Ok(());
        }
        logging::info(format!("handed to {} - waiting for it", watcher.describe()));
        match handoff::reply(config, &request, watcher).await? {
            handoff::Reply::Down { reason } => {
                let why = sandbox::not_running(config)
                    .await
                    .unwrap_or_else(|| "the watcher pushes as soon as it answers".to_string());
                bail!("{reason} - {why}");
            }
            handoff::Reply::Failed { error } => bail!(error),
            handoff::Reply::Done {
                uploaded,
                deleted,
                held,
            } => {
                logging::ok(format!(
                    "{uploaded} uploaded, {deleted} deleted, by the watcher"
                ));
                if held.is_empty() {
                    return Ok(());
                }
                guard::warn_held(&held);
                if !overwrite
                    && guard::interactive()
                    && confirm("Overwrite them with your version? [y/N] ")?
                {
                    overwrite = true;
                    continue;
                }
                logging::warn(format!(
                    "left as the sandbox has them - {}",
                    guard::OVERWRITE_HINT
                ));
                return Ok(());
            }
        }
    }
}

async fn resolve_command(config: Config, args: &ResolveArgs) -> Result<()> {
    match lock::take(&config, lock::Kind::Push).await? {
        Err(watcher)
            if checkout::same_folder(Path::new(&watcher.cartridges), &config.cartridges_dir) =>
        {
            hand_resolve(&config, &watcher, args).await
        }
        Err(watcher) => bail!(
            "{} holds the lock for another checkout - run this from the one its watcher uploads",
            watcher.describe()
        ),
        Ok(_held) => bail!(
            "no watcher is running here - held files live in a running watcher; \
             `sfcc-upload push --overwrite` replaces conflicts directly"
        ),
    }
}

async fn hand_resolve(config: &Config, watcher: &lock::Owner, args: &ResolveArgs) -> Result<()> {
    let request = handoff::submit_resolve(config, args.paths.clone(), args.keep)?;
    logging::info(format!("handed to {} - waiting for it", watcher.describe()));
    match handoff::reply(config, &request, watcher).await? {
        handoff::Reply::Down { reason } => bail!(reason),
        handoff::Reply::Failed { error } => bail!(error),
        handoff::Reply::Done { uploaded, held, .. } => {
            match args.keep {
                true => logging::ok(format!(
                    "{} file(s) kept as the sandbox has them",
                    args.paths.len()
                )),
                false => logging::ok(format!("{uploaded} file(s) overwritten with your version")),
            }
            if !held.is_empty() {
                logging::info(format!("{} file(s) still held", held.len()));
            }
            Ok(())
        }
    }
}

fn redirect(config: &Config, refusal: &str, again: bool, can_take_over: bool) -> Result<String> {
    let own = checkout::branch_version(config).filter(|_| !again);
    if let Some(own) = own
        && guard::interactive()
    {
        logging::warn(refusal);
        if confirm(&format!(
            "Upload to a code version of its own, {own}? [y/N] "
        ))? {
            return Ok(own);
        }
    }
    let take_over = match can_take_over {
        true => "\n  or upload from this checkout anyway: `sfcc-upload push --take-over`",
        false => "\n  or stop the watcher that uploads from there: `sfcc-upload stop --all`",
    };
    bail!("{refusal}\n  {}{take_over}", checkout::way_out(config))
}

async fn exclusive(config: &Config) -> Result<lock::Held> {
    match lock::take(config, lock::Kind::Push).await? {
        Ok(held) => Ok(held),
        Err(watcher) => bail!(
            "{} uploads to {} - `sfcc-upload stop` it first, or it puts the files back",
            watcher.describe(),
            config.code_version
        ),
    }
}

async fn remove_remote(config: Config, jobs: usize, args: RmArgs) -> Result<()> {
    let ctx = Ctx::new(config, jobs)?;
    let path = args.path.trim_matches('/').to_string();

    if !args.yes
        && !confirm(&format!(
            "Delete {}/{path} on {}? [y/N] ",
            ctx.config.code_version, ctx.config.hostname
        ))?
    {
        logging::info("nothing was deleted");
        return Ok(());
    }

    let _uploader = exclusive(&ctx.config).await?;
    ctx.dav
        .wait_until_ready(Some(Duration::from_secs(120)))
        .await?;
    if !ctx.dav.delete(&path).await? {
        logging::warn(format!("{path} was not there"));
        return Ok(());
    }

    let mut manifest = manifest::Manifest::load(&ctx.manifest_path);
    manifest.forget(&path);
    manifest.forget_prefix(&path);
    manifest.save(&ctx.manifest_path)?;
    logging::ok(format!("{path} deleted"));
    Ok(())
}

async fn list_remote(config: Config, jobs: usize, path: Option<String>) -> Result<()> {
    let ctx = Ctx::new(config, jobs)?;
    let url = match path {
        Some(ref inside) => ctx.dav.file_url(inside),
        None => ctx.dav.base_url().to_string(),
    };

    for entry in ctx.dav.list(&url).await? {
        let kind = if entry.is_dir { "dir " } else { "file" };
        crate::out!("{kind} {:<46} {}", entry.name, entry.modified);
    }
    Ok(())
}

fn start_detached(config: &Config, spawn: daemon::SpawnArgs) -> Result<()> {
    // Starting where a watcher already runs is a reuse, not an error: the TUI leans on this to
    // adopt the watcher of the directory it opens in, and a second start should be a no-op.
    if let Some(pid) = daemon::running_pid(config) {
        logging::ok(format!(
            "watcher already running in the background (pid {pid}) - reusing it"
        ));
        return Ok(());
    }
    // A detached watcher that cannot have the lock would only say so in its log.
    if let lock::Taken::By(Some(owner)) = lock::try_take(config, lock::Kind::Watcher)? {
        bail!(
            "{} already uploads to {} - one at a time",
            owner.describe(),
            config.code_version
        );
    }
    let pid = daemon::start(config, spawn)?;
    logging::ok(format!("watcher running in the background (pid {pid})"));
    crate::out!("  log:  {}", daemon::of(config).log.display());
    crate::out!("  stop: sfcc-upload stop");
    Ok(())
}

/// Stop this project's watcher; outside a project, the one running anywhere.
fn stop(cli: &Cli, all: bool) -> Result<()> {
    if all {
        let running = daemon::running_anywhere();
        if running.is_empty() {
            logging::info("no watcher was running");
        }
        for watcher in &running {
            daemon::stop_running(watcher)?;
            logging::ok(format!(
                "watcher stopped (pid {}) {}",
                watcher.pid,
                name(watcher)
            ));
        }
        return Ok(());
    }

    match Config::load(cli.config.clone(), cli.code_version.clone()) {
        Ok(config) => match daemon::stop(&config)? {
            Some(pid) => logging::ok(format!("watcher stopped (pid {pid})")),
            None => {
                logging::info("no watcher was running for this project");
                let elsewhere = daemon::running_anywhere();
                if !elsewhere.is_empty() {
                    logging::info(format!(
                        "{} running elsewhere - `sfcc-upload stop --all` stops {}",
                        elsewhere.len(),
                        match elsewhere.len() {
                            1 => "it",
                            _ => "them",
                        }
                    ));
                }
            }
        },
        // An explicit --config that does not load is a mistake to report,
        // not a reason to go and stop something else.
        Err(error) if cli.config.is_some() => return Err(error),
        Err(_) => match daemon::running_anywhere().as_slice() {
            [] => logging::info("no watcher was running"),
            [watcher] => {
                daemon::stop_running(watcher)?;
                logging::ok(format!(
                    "watcher stopped (pid {}) {}",
                    watcher.pid,
                    name(watcher)
                ));
            }
            several => {
                logging::warn(format!(
                    "no dw.json here, and {} watchers are running:",
                    several.len()
                ));
                for watcher in several {
                    crate::out!("  pid {:<7} {}", watcher.pid, name(watcher));
                }
                bail!(
                    "run `sfcc-upload stop` inside the project, or `sfcc-upload stop --all` to stop every one"
                );
            }
        },
    }
    Ok(())
}

fn name(watcher: &daemon::Running) -> String {
    watcher
        .description
        .clone()
        .unwrap_or_else(|| watcher.identity.clone())
}

async fn activate(config: &Config, name: Option<String>) -> Result<()> {
    let target = name.unwrap_or_else(|| config.code_version.clone());
    ocapi::Ocapi::new(config)?.activate(&target).await?;
    logging::ok(format!(
        "{target} is now the active code version on {}",
        config.hostname
    ));
    Ok(())
}

fn print_logs(config: &Config, args: &LogsArgs) -> Result<()> {
    if args.follow {
        return daemon::follow(config, args.lines);
    }
    crate::out!("{}", daemon::tail(config, args.lines)?);
    Ok(())
}

async fn report_status(config: Config, jobs: usize) -> Result<()> {
    let ctx = Ctx::new(config, jobs)?;
    let tracked = manifest::Manifest::load(&ctx.manifest_path).files.len();

    crate::out!("sandbox      {}", ctx.config.hostname);
    crate::out!("code version {}", ctx.config.code_version);
    crate::out!("cartridges   {}", ctx.config.cartridges_dir.display());
    crate::out!("watcher      {}", daemon::describe_state(&ctx.config));
    crate::out!("log          {}", daemon::of(&ctx.config).log.display());
    crate::out!("tracked      {tracked} file(s) in the local manifest");
    crate::out!(
        "availability {}",
        describe_availability(&ctx.dav.availability().await)
    );
    crate::out!(
        "active       {}",
        active::describe(&active::check(&ctx.config).await)
    );
    crate::out!(
        "ods          {}",
        sandbox::describe_for_status(&ctx.config).await
    );
    Ok(())
}

async fn diagnose(config: Config, jobs: usize) -> Result<()> {
    let ctx = Ctx::new(config, jobs)?;
    let cartridges = scan::cartridge_directories(&ctx.config)?;

    crate::out!("dw.json      {}", ctx.config.dw_json.display());
    crate::out!(
        "sandbox      {} ({:?})",
        ctx.config.hostname,
        ctx.config.instance()
    );
    crate::out!(
        "auth         {}",
        describe_credentials(&ctx.config.credentials)
    );
    crate::out!("code version {}", ctx.config.code_version);
    crate::out!(
        "cartridges   {} in {}",
        cartridges.len(),
        ctx.config.cartridges_dir.display()
    );
    crate::out!("target       {}", ctx.dav.base_url());

    let availability = ctx.dav.availability().await;
    crate::out!("availability {}", describe_availability(&availability));

    match availability {
        Availability::Unauthorized => bail!("the sandbox rejected the credentials in dw.json"),
        Availability::Unavailable(reason) => bail!("the sandbox is not reachable: {reason}"),
        Availability::MissingCodeVersion => {
            logging::warn(format!(
                "code version {} does not exist yet - push will create it",
                ctx.config.code_version
            ));
        }
        Availability::Ready => {}
    }

    let serving = active::check(&ctx.config).await;
    crate::out!("active       {}", active::describe(&serving));
    match serving {
        Serving::Other(_) | Serving::Nothing if ctx.config.ensure_active => {
            logging::info("ensure-active is on: the next push or watch activates it")
        }
        Serving::Other(_) | Serving::Nothing => logging::warn(format!(
            "the storefront does not run {} - `sfcc-upload activate`, or \"ensure-active\": true              in dw.json",
            ctx.config.code_version
        )),
        Serving::Unknown(_) if ctx.config.ensure_active => logging::info(
            "ensure-active is on, but cannot act without an API client allowed /code_versions",
        ),
        Serving::Ours | Serving::Unknown(_) => {}
    }

    let files = scan::scan(&ctx.config, &ctx.ignore)?;
    let bytes: u64 = files.iter().map(|file| file.size).sum();
    crate::out!(
        "local        {} file(s), {}",
        files.len(),
        human_bytes(bytes)
    );
    logging::ok("configuration looks usable");
    Ok(())
}

async fn clean(config: Config, jobs: usize, args: CleanArgs) -> Result<()> {
    let ctx = Ctx::new(config, jobs)?;
    let names: Vec<String> = scan::cartridge_directories(&ctx.config)?
        .iter()
        .filter_map(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .collect();

    let target = match args.remove_version {
        true => format!("code version {} entirely", ctx.config.code_version),
        false => format!(
            "{} cartridge folder(s) from {}",
            names.len(),
            ctx.config.code_version
        ),
    };
    if !args.yes
        && !confirm(&format!(
            "Delete {target} on {}? [y/N] ",
            ctx.config.hostname
        ))?
    {
        logging::info("nothing was deleted");
        return Ok(());
    }

    let _uploader = exclusive(&ctx.config).await?;
    ctx.dav
        .wait_until_ready(Some(Duration::from_secs(120)))
        .await?;
    if args.remove_version {
        ctx.dav.delete_code_version().await?;
        logging::ok(format!("code version {} deleted", ctx.config.code_version));
    } else {
        let deleted = push::delete_paths(&ctx, &names).await?;
        logging::changes(logging::Change::Deleted, &deleted.gone);
        if !deleted.failed.is_empty() {
            bail!(
                "{} cartridge folder(s) could not be deleted",
                deleted.failed.len()
            );
        }
        logging::ok(format!(
            "{} cartridge folder(s) deleted",
            deleted.gone.len()
        ));
    }
    let _ = std::fs::remove_file(&ctx.manifest_path);
    Ok(())
}

async fn list_versions(config: Config, jobs: usize) -> Result<()> {
    let ctx = Ctx::new(config, jobs)?;
    let entries = ctx
        .dav
        .list(ctx.dav.root_url().to_string().as_str())
        .await?;

    for entry in entries.iter().filter(|entry| entry.is_dir) {
        let marker = if entry.name == ctx.config.code_version {
            "*"
        } else {
            " "
        };
        crate::out!("{marker} {:<28} {}", entry.name, entry.modified);
    }
    Ok(())
}

fn confirm(question: &str) -> Result<bool> {
    crate::outp!("{question}");
    std::io::stdout().flush().ok();
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .context("cannot read the answer")?;
    Ok(matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
}

fn describe_availability(availability: &Availability) -> String {
    match availability {
        Availability::Ready => "ready".to_string(),
        Availability::MissingCodeVersion => "reachable, code version missing".to_string(),
        Availability::Unauthorized => "credentials rejected (HTTP 401/403)".to_string(),
        Availability::Unavailable(reason) => format!("unavailable: {reason}"),
    }
}

fn describe_credentials(credentials: &Credentials) -> String {
    match credentials {
        Credentials::Basic { username, .. } => format!("basic, user {username}"),
        Credentials::OAuth { client_id, .. } => format!("oauth client {client_id}"),
    }
}
