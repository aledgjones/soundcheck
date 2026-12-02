use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use soundcheck::run::Run;
use soundcheck::run::event::Event;
use soundcheck::suite::config::Platform;
use soundcheck::{VERSION, lint, serve, suite};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use tokio::signal::unix::{SignalKind, signal};

#[derive(Parser)]
#[command(name = "soundcheck", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check a suite's config and specs; exits 1 if anything is wrong.
    Lint {
        /// The suite folder (the one holding suite.yaml).
        suite: PathBuf,
    },
    /// Start a run: lint, guard, then serve the MCP tools and event stream until stopped.
    Run(RunArgs),
    /// Run one driver command on the emulator or simulator, outside a run: `soundcheck drive ios see`.
    Drive {
        platform: String,
        /// The suite folder, for the app's id (default: the current folder).
        #[arg(long, default_value = ".")]
        suite: PathBuf,
        #[command(subcommand)]
        action: soundcheck::drive::Action,
    },
    /// Manage a `match` reference: adopt a run's capture as the reference, or set the bars from a run's scores.
    Reference {
        /// The suite folder (the one holding suite.yaml).
        suite: PathBuf,
        /// The reference's name, as specs pass it to `match`.
        name: String,
        /// The run: its folder, or its id (or a unique start of it).
        #[arg(long)]
        run: PathBuf,
        /// Make this platform's capture the reference (clears the bars).
        #[arg(long, conflicts_with = "bars")]
        adopt: Option<String>,
        /// Set each platform's bar from what it scored in the run; a bar only tightens.
        #[arg(long)]
        bars: bool,
        /// With `--bars`, let a bar rise too.
        #[arg(long, requires = "bars")]
        loosen: bool,
    },
    /// Open Chrome on the suite's web profile to sign in to Google by hand, once; runs start from a copy of it.
    WebProfile {
        /// The suite folder (the one holding suite.yaml).
        #[arg(default_value = ".")]
        suite: PathBuf,
    },
    /// What a run cost: each tester attempt's tokens, calls by tool and working time, each reviewer's tokens and
    /// time, and the whole run's total.
    Usage {
        /// The run's folder.
        run: PathBuf,
        /// Another run's folder: pairs each spec on each platform with its last attempt there and shows the change,
        /// then the two runs' totals, reviewers included.
        #[arg(long)]
        compare: Option<PathBuf>,
        /// Add usage from a TSV (token, tokens, calls, duration_ms) to a run recorded before soundcheck kept it.
        #[arg(long, conflicts_with = "compare")]
        import: Option<PathBuf>,
    },
    /// Show the suite's runs in the browser, finished or not, without a run going: `--open latest` opens the newest.
    Serve {
        /// The suite folder (the one holding suite.yaml).
        suite: PathBuf,
        #[arg(long, default_value_t = 7357)]
        port: u16,
        /// A run to open (its folder name), or `latest`; without it, the list of runs opens.
        #[arg(long)]
        open: Option<String>,
        /// Print the address without opening the browser.
        #[arg(long)]
        no_open: bool,
        /// Also open the page through an ngrok tunnel, behind Google sign-in for suite.yaml's `remote.allow`.
        #[arg(long)]
        remote: bool,
    },
    /// Wait until the run needs its coordinator, say why and exit: the run paused itself, a claim no reviewer
    /// settled, an install ending, a restart or a reset that failed, a long wait for a busy Mac, every row filed, a
    /// start that failed, the server stopping. Run it in the
    /// background and again after each exit: it keeps its own place in the run's folder, so nothing is missed.
    Attention {
        /// The run's folder (holding server.json).
        run: PathBuf,
    },
    /// Print one line per run event, replaying from a cursor: for looking into a run, not for waiting on one.
    Events {
        /// The run's folder (holding server.json).
        run: PathBuf,
        /// Only events after this sequence number.
        #[arg(long, default_value_t = 0)]
        after: u64,
        /// Print what the journal holds now and exit, instead of following the live stream.
        #[arg(long)]
        once: bool,
    },
    /// Whether a platform can take a spec: exits 0 when it can, else 1 with why it's held (a restart, a busy Mac).
    Ready {
        /// The run's folder (holding server.json).
        run: PathBuf,
        platform: String,
        /// Ask every 15 s until the platform is free, then exit; for running in the background after a held dispatch.
        #[arg(long)]
        wait: bool,
    },
    /// Open or close the remote link to a run already going: an ngrok tunnel behind Google sign-in for suite.yaml's
    /// `remote.allow`, as `--remote` opens at start. Prints the run's remote address.
    Remote {
        /// The run's folder (holding server.json).
        run: PathBuf,
        state: OnOff,
    },
    /// The plugin's MCP server over stdio: forwards each tool call to the run serving on the port.
    Mcp {
        #[arg(long, default_value_t = 7357)]
        port: u16,
    },
    /// The plugin's hooks, which Claude Code runs with the hook's input on stdin.
    #[command(hide = true)]
    Hook {
        #[arg(value_parser = ["session-start"])]
        event: String,
        #[arg(long, default_value_t = 7357)]
        port: u16,
    },
    /// Each platform's scratch backend (suite.yaml `hooks.stack-up`): a run starts and removes them; `down` removes
    /// any a server left, and refuses while a run's server is up.
    Stack {
        #[arg(value_parser = ["status", "down"])]
        action: String,
        /// The suite folder (default: the current folder).
        #[arg(long, default_value = ".")]
        suite: PathBuf,
    },
    /// The suite's network proxy (suite.yaml `network`): runs and drive commands start it when it isn't up.
    Proxy {
        #[arg(value_parser = ["serve", "status", "stop"])]
        action: String,
        /// The suite folder (default: the current folder).
        #[arg(long, default_value = ".")]
        suite: PathBuf,
        /// The platform whose proxy it is, when each has its own (needed for `serve`; others act on every one).
        #[arg(long)]
        platform: Option<String>,
    },
}

#[derive(clap::Args)]
struct RunArgs {
    suite: PathBuf,
    /// Platforms to run (default: every platform in suite.yaml).
    #[arg(long, value_delimiter = ',')]
    platforms: Vec<String>,
    /// Features or spec IDs to run, e.g. `help,scores/003-add-part` (default: every spec). Only these become
    /// rows, so the verdict covers exactly the scope.
    #[arg(long, value_delimiter = ',')]
    scope: Vec<String>,
    /// Open an existing run instead of starting a new one: its id (or a unique start of it) or its folder. A run
    /// stays open until it's closed, and opening it never changes its rows.
    #[arg(long, alias = "resume")]
    open: Option<PathBuf>,
    #[arg(long, default_value_t = 7357)]
    port: u16,
    /// The run's title, e.g. "Release 2.17.1", shown as the page's title.
    #[arg(long, alias = "title")]
    label: Option<String>,
    /// Don't open the live page in the browser when the run starts.
    #[arg(long)]
    no_open: bool,
    /// Tester silence between tool calls before its spec counts as stalled.
    #[arg(long, default_value_t = 120)]
    stall_seconds: u64,
    /// How long a dispatched tester has to make its first tool call before its spec counts as stalled.
    #[arg(long, default_value_t = 600)]
    first_call_seconds: u64,
    /// How long one prepare step may take before its reset fails (retried twice, then BLOCKED). Raise it for the
    /// whole run when a project's seeding is slow.
    #[arg(long, default_value_t = 60)]
    prepare_timeout: u64,
    /// Show the devices to watch the run (Chrome, Simulator.app, and the window of an emulator soundcheck restarts),
    /// rather than headless. Look only: a click or resize in one can steer a test.
    #[arg(long)]
    headed: bool,
    /// Build and install the current tree on every platform before starting, with the suite's install hook (web's
    /// start hook then serves the new build). Without it, only a platform whose build can't be identified is built.
    #[arg(long)]
    install: bool,
    /// A trial on uncommitted code, not a regression result: every project hook gets `SOUNDCHECK_UNCOMMITTED=1`, so
    /// it may accept a build no commit identifies, the page and report say so, and the run files no tickets. Set
    /// when a run starts; an opened run keeps what it started with.
    #[arg(long)]
    uncommitted: bool,
    /// Also open the live page through an ngrok tunnel, behind Google sign-in for suite.yaml's `remote.allow`.
    /// Read-only: the tunnel passes only the page's GETs, never `/mcp`.
    #[arg(long)]
    remote: bool,
    /// What the run is testing, in a sentence or two (the release's changes, the fix being checked): every reviewer
    /// is told, so it judges a claim knowing what changed. Kept with the run; given again on `--open`, it replaces it.
    #[arg(long)]
    about: Option<String>,
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Lint { suite } => return lint_command(&suite),
        Command::Run(args) => run_command(args),
        Command::Events { run, after, once } => events_command(&run, after, once),
        Command::Attention { run } => attention_command(&run),
        Command::Ready {
            run,
            platform,
            wait,
        } => ready_command(&run, &platform, wait),
        Command::Remote { run, state } => remote_command(&run, state == OnOff::On),
        Command::Proxy {
            action,
            suite,
            platform,
        } => tokio::runtime::Runtime::new()
            .map_err(anyhow::Error::from)
            .and_then(|rt| rt.block_on(proxy_command(&action, &suite, platform)))
            .map(|out| println!("{out}")),
        Command::Stack { action, suite } => stack_command(&action, &suite),
        Command::Hook { event, port } => return hook_command(&event, port),
        Command::Mcp { port } => tokio::runtime::Runtime::new()
            .map_err(anyhow::Error::from)
            .and_then(|rt| rt.block_on(soundcheck::bridge::bridge(port))),
        Command::Usage {
            run,
            compare,
            import,
        } => match import {
            Some(tsv) => import_usage(&run, &tsv),
            None => usage_command(&run, compare.as_deref()),
        },
        Command::Serve {
            suite,
            port,
            open,
            no_open,
            remote,
        } => serve_command(&suite, port, open, !no_open, remote),
        Command::Reference {
            suite,
            name,
            run,
            adopt,
            bars,
            loosen,
        } => reference_command(&suite, &name, &run, adopt, bars, loosen),
        Command::WebProfile { suite } => web_profile_command(&suite),
        Command::Drive {
            platform,
            suite,
            action,
        } => tokio::runtime::Runtime::new()
            .map_err(anyhow::Error::from)
            .and_then(|rt| rt.block_on(soundcheck::drive::drive(&suite, &platform, action)))
            .map(|out| println!("{out}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.is::<AlreadySaid>() => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("soundcheck: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn reference_command(
    root: &Path,
    name: &str,
    run: &Path,
    adopt: Option<String>,
    bars: bool,
    loosen: bool,
) -> anyhow::Result<()> {
    use soundcheck::references;

    let suite = suite::load(root);
    let config = suite.config.as_ref().context("suite.yaml")?;
    let run = soundcheck::run::saved::find_run(&suite::reports_dir(root, config), run)?;
    let dir = root.join("references");
    if !references::valid_name(name) {
        anyhow::bail!("{name}: letters, digits, - and _ only");
    }

    match (adopt, bars) {
        (Some(platform), _) => {
            let platform = config.platform(&platform).map_err(anyhow::Error::msg)?;
            references::adopt(&dir, &run, name, platform)?;
            println!(
                "{platform}'s capture is now the {name} reference; set the bars from a run against it with --bars"
            );
        }
        (None, true) => {
            let platforms: Vec<Platform> = config.platforms.keys().copied().collect();
            for line in references::set_bars(&dir, &run, name, &platforms, loosen)? {
                println!("{line}");
            }
        }
        (None, false) => anyhow::bail!("give --adopt <platform> or --bars"),
    }
    Ok(())
}

fn lint_command(root: &Path) -> ExitCode {
    let suite = suite::load(root);
    let problems = lint::lint(&suite, VERSION);
    for p in &problems {
        eprintln!("{}: {}", root.join(&p.path).display(), p.message);
    }
    if problems.is_empty() {
        println!(
            "{} specs in {} features: ok",
            suite.specs.len(),
            suite.features.len()
        );
        ExitCode::SUCCESS
    } else {
        eprintln!("{} problems", problems.len());
        ExitCode::FAILURE
    }
}

fn web_profile_command(root: &Path) -> Result<()> {
    let suite = suite::load(root);
    let profile = suite
        .config
        .iter()
        .flat_map(|c| c.platforms.values())
        .find_map(suite::config::PlatformConfig::profile_dir)
        .context("suite.yaml gives no chrome platform a chrome-profile")?;
    println!(
        "Chrome is opening on {}: sign in to Google as the suite's account, then quit Chrome (⌘Q). Runs start from a copy.",
        profile.display()
    );
    soundcheck_driver::web::open_profile(&profile, "https://accounts.google.com/")?;
    println!("saved {}", profile.display());
    Ok(())
}

fn run_command(args: RunArgs) -> Result<()> {
    let RunArgs {
        suite: root,
        platforms,
        scope,
        open,
        port,
        label,
        no_open,
        stall_seconds,
        first_call_seconds,
        prepare_timeout,
        headed,
        install,
        uncommitted,
        remote,
        about,
    } = args;
    let (root, scope, open_page) = (root.as_path(), scope.as_slice(), !no_open);
    let suite = suite::load(root);
    let problems = lint::lint(&suite, VERSION);
    if !problems.is_empty() {
        bail!(
            "the suite doesn't lint clean ({} problems); run `soundcheck lint {}`",
            problems.len(),
            root.display()
        );
    }
    let config = suite.config.as_ref().context("suite.yaml")?;
    let remote = remote_allow(remote, config)?;
    // Preflight: every check passes before anything runs, or the run refuses with the reason.
    let mut checks = Vec::new();
    if let Some(note) = take_port(port)? {
        pass(&mut checks, note);
    }
    pass(
        &mut checks,
        format!("the suite lints clean ({} specs)", suite.specs.len()),
    );
    // The stacks and the guard run inside the runtime, after `suite` has moved into it.
    let stack_config = config.clone();
    let resume = open
        .map(|wanted| soundcheck::run::saved::find_run(&suite::reports_dir(root, config), &wanted))
        .transpose()?;
    // A resumed run keeps how it was started, unless told otherwise.
    let saved = resume
        .as_deref()
        .and_then(|dir| soundcheck::run::saved::read_info(dir).ok());

    // Results from a committed build and an uncommitted one never share a run.
    if uncommitted && saved.as_ref().is_some_and(|info| !info.uncommitted) {
        bail!(
            "--uncommitted: this run started on committed code, so it can't take a trial; start a new run with --uncommitted"
        );
    }

    let uncommitted = uncommitted || saved.as_ref().is_some_and(|info| info.uncommitted);
    let run_env = serve::hooks::RunEnv { uncommitted };
    let platforms = platforms
        .iter()
        .map(|name| config.platform(name))
        .collect::<Result<Vec<Platform>, String>>()
        .map_err(anyhow::Error::msg)?;
    // On resume, `--platforms` only adds: dropping a platform would orphan its rows in the journal.
    let platforms: Vec<Platform> = match (platforms.is_empty(), &saved) {
        (false, Some(info)) => {
            let mut all = info.platforms.clone();
            for p in platforms {
                if !all.contains(&p) {
                    all.push(p);
                }
            }
            all
        }
        (false, None) => platforms,
        (true, Some(info)) => info.platforms.clone(),
        (true, None) => config.platforms.keys().copied().collect(),
    };
    // A resumed run's platforms come from run.json, written under the suite as it was then.
    if let Some(gone) = platforms
        .iter()
        .find(|p| !config.platforms.contains_key(*p))
    {
        bail!(
            "this run's platform {gone} isn't in suite.yaml any more ({}); put it back to open the run",
            config.platform(gone.as_str()).unwrap_err()
        );
    }

    let added: Vec<Platform> = saved.as_ref().map_or_else(Vec::new, |info| {
        platforms
            .iter()
            .copied()
            .filter(|p| !info.platforms.contains(p))
            .collect()
    });
    // Likewise `--scope` only adds, so no row in the journal is orphaned: the run opens with its saved scope and
    // new specs join through the journal.
    let (plan, added_specs, scope) = match &saved {
        Some(info) => soundcheck::run::saved::resume_plan(&suite, &platforms, &info.scope, scope)?,
        None => (
            soundcheck::run::saved::plan_for(&suite, &platforms, scope)?,
            Vec::new(),
            scope.to_vec(),
        ),
    };
    // A label given on resume is a relabel, journalled once the run is open, so it outlasts this server.
    let relabel_to = label.clone().filter(|_| resume.is_some());
    let saved_label = saved.as_ref().map(|i| i.label.clone());
    let label = label.or_else(|| saved.as_ref().map(|i| i.label.clone()));
    let resuming = resume.is_some();
    // A new run's folder is named by its id, the same key its page and `--open` use.
    let id = soundcheck::run::saved::new_id();
    let run_dir = match resume {
        Some(dir) => dir,
        None => suite::reports_dir(root, config).join(&id),
    };
    std::fs::create_dir_all(&run_dir)?;
    let run_dir = std::fs::canonicalize(&run_dir)?;
    let mut run = Run::open(
        plan,
        &run_dir.join(soundcheck::run::saved::JOURNAL_FILE),
        serve::now_ms(),
    )?;
    if resuming {
        let interrupted = run.interrupt_running(serve::now_ms())?;
        if interrupted > 0 {
            println!("{interrupted} spec(s) were running when the server stopped: queued again");
        }
        // Specs first: a platform added with them may have rows only among the new specs.
        if !added_specs.is_empty() {
            let ids: Vec<String> = added_specs.iter().map(|s| s.id.clone()).collect();
            soundcheck::run::saved::snapshot_specs(&run_dir, &suite, &ids)?;
            run.add_specs(serve::now_ms(), added_specs)?;
            println!("added {} to the run: their rows join it", ids.join(", "));
        }
        if !added.is_empty() {
            run.add_platforms(serve::now_ms(), added.clone())?;
            println!(
                "added {} to the run: its specs in scope join it",
                added
                    .iter()
                    .map(Platform::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        if let Some(info) = saved
            .as_ref()
            .filter(|i| i.scope != scope || !added.is_empty() || i.id.is_empty())
        {
            soundcheck::run::saved::write_info(
                &run_dir,
                &soundcheck::run::saved::RunInfo {
                    id: if info.id.is_empty() {
                        soundcheck::run::saved::new_id()
                    } else {
                        info.id.clone()
                    },
                    platforms: platforms.clone(),
                    scope: scope.clone(),
                    ..info.clone()
                },
            )?;
        }
    }
    let stall_ms = stall_seconds * 1000;

    let label = label.unwrap_or_else(|| {
        root.file_name()
            .map_or_else(|| "regression".into(), |n| n.to_string_lossy().into_owned())
    });
    if !resuming || saved.is_none() {
        soundcheck::run::saved::save(
            &run_dir,
            &soundcheck::run::saved::RunInfo {
                id: id.clone(),
                suite: std::fs::canonicalize(root)?,
                label: label.clone(),
                platforms: platforms.clone(),
                scope: scope.clone(),
                uncommitted,
            },
            &suite,
        )?;
    }
    // Listed among the runs from the start, even if the server dies before anything happens.
    std::fs::write(
        run_dir.join(serve::SUMMARY_FILE),
        soundcheck::report::run_summary(&run, &label, uncommitted).to_string(),
    )?;
    // What the run is testing stays with it, so a run opened again tells its reviewers the same.
    let about_file = run_dir.join(soundcheck::run::saved::ABOUT_FILE);

    if let Some(about) = &about {
        std::fs::write(&about_file, about)?;
    }

    let about = std::fs::read_to_string(&about_file).ok();
    // The chrome platform the run serves its site for, with that site's command and the routes it may go through.
    let served = config.served();
    let web_routes = served
        .as_ref()
        .and_then(|s| soundcheck::network::routes(config, s.platform));
    let root_dir = root.to_path_buf();
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        // Each platform's blank backend, removed when this block ends, however it ends. Declared first, so it's
        // removed last, after the server has stopped.
        let mut _stacks = Vec::new();
        // Caught from the start rather than left to kill the process, so the stacks come down even mid-preflight
        // (a build takes many minutes).
        let mut terminate = signal(SignalKind::terminate())?;
        let mut hangup = signal(SignalKind::hangup())?;
        let mut hub = serve::Hub::new(suite, run, label, run_dir.clone(), stall_ms);
        if let Some(only) = std::sync::Arc::get_mut(&mut hub) {
            only.headed = headed;
            only.uncommitted = uncommitted;
            only.start_ms = first_call_seconds * 1000;
            only.prepare_timeout = std::time::Duration::from_secs(prepare_timeout);
            only.about = about;
        }
        if let Some(new) = relabel_to {
            hub.with_run(|run, now| {
                let current = run.state().label.clone().or(saved_label);
                if current.as_deref() == Some(new.as_str()) {
                    return Ok(());
                }
                run.relabel(now, &new, "given on resume")
            })?;
        }
        // The page and the remote view come up first, so a start that takes many minutes (a build) is watched there.
        hub.begin_start(checks.clone());
        let server = serve::start(hub.clone(), port).await?;
        let url = format!("http://{}", server.addr);
        let key = soundcheck::run::saved::page_key(&run_dir);
        // Written as soon as the server listens, so `soundcheck remote`, `events` and `ready` reach it while the run
        // starts; dispatch and `ready` say the run is still starting until it has.
        let info = serde_json::json!({
            "url": url,
            "mcp": format!("{url}/mcp"),
            "run": run_dir,
        });
        std::fs::write(
            run_dir.join("server.json"),
            serde_json::to_string_pretty(&info)?,
        )?;
        // The id is said before the checks run, so a start that fails can still be opened again.
        let run_id = soundcheck::run::saved::read_info(&run_dir)
            .map(|info| info.id)
            .unwrap_or_default();
        println!("run {run_id}; the live page is at {url}/{key}/ while the run starts");
        // However the run ends, the web app and the remote tunnel stop with it.
        let _services = StopsServices(hub.clone());
        // The hub holds the tunnel, so `soundcheck remote` can close it or open one later.
        if let Some(allow) = &remote {
            match hub.remote(true).await {
                Ok(Some(at)) => println!(
                    "remote: this run is at {at} (Google sign-in for {}; read-only)",
                    allow.join(", ")
                ),
                Ok(None) => {}
                Err(error) => eprintln!("remote: no tunnel: {error:#}"),
            }
        }
        if open_page {
            let _ = std::process::Command::new("open")
                .arg(format!("{url}/{key}/"))
                .spawn();
        }
        let pass = |check: String| {
            println!("✓ {check}");
            hub.start_passed(check);
        };
        let preflight = async {
        // The server launches every tester and reviewer itself, so Claude Code must be there before anything is built.
        hub.start_step("checking Claude Code can launch the testers");
        let claude = serve::agents::check().await?;
        pass(format!("Claude Code launches the testers and reviewers ({claude})"));
        let records = soundcheck::stack::records_dir(&root_dir, &stack_config);
        let starting = soundcheck::stack::Live::Wait(platforms.clone());
        hub.start_step("clearing stacks earlier runs left");
        for note in soundcheck::stack::reap(&records, starting).await? {
            pass(note);
        }
        for &platform in &platforms {
            let started = std::time::Instant::now();
            hub.start_step(format!("{platform}: starting a blank stack"));
            if let Some(stack) =
                soundcheck::stack::up(&root_dir, &stack_config, platform, run_env).await?
            {
                _stacks.push(stack);
                pass(format!(
                    "{platform}: a blank stack is up ({} s)",
                    started.elapsed().as_secs()
                ));
            }
        }
        // Each platform's own guard, against its own stack.
        for &platform in &platforms {
            hub.start_step(format!("{platform}: running the guard"));
            let guard = &stack_config.of(&platform).hooks.guard;
            let said = serve::hooks::run(&root_dir, guard, serve::hooks::GUARD_TIMEOUT, run_env)
                .await
                .context("the guard hook refused")?;
            let said = said.trim();
            let whose = format!("{platform}: the guard passed");
            pass(if said.is_empty() {
                whose
            } else {
                format!("{whose}: {said}")
            });
        }
        // The web app under test, if the suite starts one: the hub keeps it as long as the run, and an install of
        // web starts it again.
        if let Some(served) = &served
            && platforms.contains(&served.platform)
        {
            // The run waits on `url`, which may itself go through the proxy.
            if let Some(routes) = &web_routes {
                soundcheck::network::ensure(&root_dir, served.platform, routes).await?;
            }
            println!("starting the web app: {}", served.command);
            hub.start_step("starting the web app");
            hub.start_web_app().await?;
        }
        // Every device answers before anything is built, so a missing emulator or one too old shows in seconds, not
        // after a build. Launching the app waits for the install.
        for &platform in &platforms {
            hub.start_step(format!("{platform}: connecting to the device"));
            hub.on_device(platform, async |_| Ok(()))
                .await
                .with_context(|| format!("{platform} isn't ready to test"))?;
            pass(format!(
                "{platform}: the device is there and soundcheck can drive it"
            ));
        }
        hub.start_step("waiting for the Mac to settle");
        let settled = serve::wait_for_calm_host().await;
        // Results count only for an identified build, so a platform without one is built before anything runs.
        for &platform in &platforms {
            hub.start_step(format!("{platform}: identifying the installed build"));
            let timed_out = |why: &anyhow::Error| why.chain().any(|e| e.is::<serve::hooks::TimedOut>());
            let mut unknown = hub.read_build(platform).await.err();

            // A hook that times out is more often a device that has stopped answering than a stuck hook (SA-1053:
            // an emulator whose adb took 54 s was reported as the hook's fault). Ask the device something quick
            // first, and restart one that doesn't answer, as a run does for a degraded device.
            if unknown.as_ref().is_some_and(timed_out) && !hub.device_answers(platform).await {
                println!(
                    "{platform}: the build-identity hook timed out because the device isn't answering; restarting it"
                );
                hub.start_step(format!("{platform}: restarting a device that isn't answering"));
                hub.restart_device(platform).await.with_context(|| {
                    format!("{platform}: the device isn't answering and couldn't be restarted")
                })?;
                pass(format!("{platform}: the device wasn't answering and was restarted"));
                hub.start_step(format!("{platform}: identifying the installed build"));
                unknown = hub.read_build(platform).await.err();

                if let Some(why) = unknown.as_ref().filter(|why| timed_out(why)) {
                    bail!(
                        "{platform}: {why:#}, on a device that was restarted because it had stopped answering; check the device, then the hook"
                    );
                }
            }

            if let Some(why) = &unknown
                && timed_out(why)
            {
                if settled {
                    bail!(
                        "{platform}: {why:#} on a settled Mac, so the hook itself is stuck; fix it rather than rebuilding"
                    );
                }
                bail!(
                    "{platform}: {why:#} while the Mac was still busy; start the run again once it has settled"
                );
            }
            if !(install || unknown.is_some()) {
                continue;
            }
            match &unknown {
                Some(why) if !install => {
                    println!("{platform}: the installed build can't be identified ({why:#}); building and installing it now, which takes several minutes");
                }
                _ => println!("{platform}: building and installing the current tree, which takes several minutes"),
            }
            hub.start_step(format!("{platform}: building and installing the app"));
            hub.install(platform).await?;
            // The device connected above, so Chrome's worker has already cached the build this one replaces.
            hub.forget_old_build(platform).await?;
        }
        hub.start_step("identifying the builds");
        let problems = hub.read_builds(&platforms).await;
        if !problems.is_empty() {
            bail!("the build can't be identified on {}", problems.join("; "));
        }

        for &platform in &platforms {
            if let Some(build) =
                hub.with_run(|run, _| Ok(run.state().builds.get(&platform).cloned()))?
            {
                pass(format!("{platform} has build {}", build.label()));
            }
        }
        // Devices and the app: connected and launched. Whether a spec's start screen is right is its tester's to check.
        for &platform in &platforms {
            hub.start_step(format!("{platform}: launching the app"));
            hub.on_device(platform, async |d| soundcheck_driver::Device::launch(&d.device).await)
                .await
                .with_context(|| format!("{platform} isn't ready to test"))?;
            pass(format!("{platform}: the device answers and the app launched"));
        }
        hub.with_run(|run, now| run.preflight(now, hub.start_checks()))?;
        anyhow::Ok(())
        };
        // Whatever preflight started is dropped with it, the stacks after, as on any other way out.
        let started = tokio::select! {
            ready = preflight => ready,
            stopped = tokio::signal::ctrl_c() => {
                stopped?;
                server.shutdown.cancel();
                return Ok(());
            }
            _ = terminate.recv() => {
                let _ = writeln!(std::io::stderr(), "stopped (SIGTERM) before the run started");
                server.shutdown.cancel();
                return Ok(());
            }
            _ = hangup.recv() => {
                server.shutdown.cancel();
                return Ok(());
            }
        };
        match started {
            Ok(()) => {}
            Err(why) => {
                // Said now, so whoever started the run hears at once; `soundcheck attention` reads it from the server
                // and the page shows it until a new run takes the
                // port, the server is stopped, or the wait runs out.
                eprintln!("soundcheck: {why:#}");
                eprintln!("soundcheck: once that's fixed, start run {run_id} again with --open {run_id}");
                hub.start_failed(format!("{why:#}"));
                drop(_stacks);
                if remote.is_some() || open_page {
                    println!("the page shows why for {} min", FAILED_START_SHOWN_MS / 60_000);
                }
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = terminate.recv() => {}
                    _ = hangup.recv() => {}
                    _ = server.shutdown.cancelled() => {}
                    _ = tokio::time::sleep(std::time::Duration::from_millis(FAILED_START_SHOWN_MS)) => {}
                }
                server.shutdown.cancel();
                let _ = server.handle.await;
                // The folder stays (SA-1054): the run keeps its id and its page's address, so once what stopped the
                // start is fixed, `--open` starts it again as the same run.
                return Err(AlreadySaid.into());
            }
        };
        let _ = hub.url.set(url.to_string());
        hub.started();
        // From here the server runs the suite itself: it dispatches each row, launches its tester and has every
        // claim reviewed (SA-1049, SA-1050).
        serve::orchestrate::start(&hub);
        let id = soundcheck::run::saved::read_info(&run_dir)
            .map(|info| info.id)
            .unwrap_or_default();
        println!(
            "soundcheck {VERSION}: run {id} in {}; open it again with --open {id}",
            run_dir.display()
        );
        println!("MCP at {url}/mcp; the live page is at {url}/{key}/");
        // Nothing is printed after a hangup: the terminal is gone, and a failed print would panic before the stacks
        // come down.
        tokio::select! {
            stopped = tokio::signal::ctrl_c() => stopped?,
            _ = terminate.recv() => println!("stopped (SIGTERM)"),
            _ = hangup.recv() => {}
            _ = server.shutdown.cancelled() => println!("stepped down for a new run on the port"),
        }
        server.shutdown.cancel();
        let _ = server.handle.await;
        Ok(())
    })
}

/// Stops what the run started outside its own process on any way out: the web app and the remote tunnel.
struct StopsServices(std::sync::Arc<serve::Hub>);

impl Drop for StopsServices {
    fn drop(&mut self) {
        self.0.stop_web_app();
        self.0.stop_remote();
    }
}

/// The allow list `--remote` needs, refused before anything starts when suite.yaml has none.
fn remote_allow(remote: bool, config: &suite::config::SuiteConfig) -> Result<Option<Vec<String>>> {
    if !remote {
        return Ok(None);
    }

    let allow = &config
        .remote
        .as_ref()
        .context("`--remote` needs `remote: { allow: [<Google email>] }` in suite.yaml")?
        .allow;
    soundcheck::remote::policy(allow, 0)?;
    Ok(Some(allow.clone()))
}

/// A tunnel that won't open is reported, not fatal: the run matters more than the remote view.
async fn open_remote(
    allow: Option<&[String]>,
    port: u16,
    dir: &Path,
) -> Option<soundcheck::remote::Tunnel> {
    let allow = allow?;

    match soundcheck::remote::start(port, allow, dir).await {
        Ok(tunnel) => {
            println!(
                "remote: {}/ (Google sign-in for {}; read-only)",
                tunnel.url,
                allow.join(", ")
            );
            Some(tunnel)
        }
        Err(error) => {
            eprintln!("remote: no tunnel: {error:#}");
            None
        }
    }
}

fn serve_command(
    root: &Path,
    port: u16,
    open: Option<String>,
    open_page: bool,
    remote: bool,
) -> Result<()> {
    let suite = suite::load(root);
    let config = suite.config.as_ref().context("no suite.yaml")?;
    let remote = remote_allow(remote, config)?;
    let dir = suite::reports_dir(root, config);
    let reports = serve::reports::Reports {
        dir: dir.clone(),
        current: None,
    };
    let path = match open.as_deref() {
        None => "/".to_string(),
        Some(name) => {
            let runs = serve::reports::list(&reports);
            let found = if name == "latest" {
                runs.first()
            } else {
                runs.iter().find(|(n, _, _)| n == name)
            };
            let (_, _, link) =
                found.with_context(|| format!("no run {name} in {}", dir.display()))?;
            format!(
                "/{}",
                link.as_deref()
                    .with_context(|| format!("{name} has nothing to show"))?
            )
        }
    };
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        let records = soundcheck::stack::records_dir(root, config);
        match soundcheck::stack::reap(&records, soundcheck::stack::Live::Skip).await {
            Ok(removed) => removed.iter().for_each(|note| println!("{note}")),
            Err(why) => eprintln!("soundcheck: {why:#}"),
        }
        let server = serve::start_reports(dir.clone(), port).await?;
        let url = format!("http://{}{path}", server.addr);
        println!(
            "soundcheck {VERSION}: runs at http://{}/; showing {url}",
            server.addr
        );
        let _tunnel = open_remote(remote.as_deref(), server.addr.port(), &dir).await;
        if open_page {
            let _ = std::process::Command::new("open").arg(&url).spawn();
        }
        tokio::select! {
            stopped = tokio::signal::ctrl_c() => stopped?,
            _ = server.shutdown.cancelled() => println!("stepped down for a new run on the port"),
        }
        server.shutdown.cancel();
        let _ = server.handle.await;
        Ok(())
    })
}

fn stack_command(action: &str, root: &Path) -> Result<()> {
    let suite = suite::load(root);
    let config = suite.config.as_ref().context("no suite.yaml")?;
    if config
        .platforms
        .values()
        .all(|p| p.hooks.stack_down.is_none())
    {
        bail!("suite.yaml has no stack hooks");
    }

    let records = soundcheck::stack::records_dir(root, config);
    if action == "status" {
        let found = soundcheck::stack::records(&records);
        if found.is_empty() {
            println!("no stacks: none started by a server is still recorded");
        }
        for (_, record) in found {
            let owner = if record.owner_alive() {
                "running"
            } else {
                "gone, so the next run or `soundcheck stack down` removes it"
            };
            println!(
                "{}: started by soundcheck pid {} ({owner})",
                record.platform, record.pid
            );
        }
        return Ok(());
    }
    tokio::runtime::Runtime::new()?.block_on(async {
        for note in soundcheck::stack::reap(&records, soundcheck::stack::Live::Refuse).await? {
            println!("{note}");
        }
        // Without a record too: a stack started by hand, or one whose record was lost, still goes.
        for (platform, p) in &config.platforms {
            let Some(down) = &p.hooks.stack_down else {
                continue;
            };

            serve::hooks::run(
                root,
                down,
                soundcheck::stack::DOWN_TIMEOUT,
                serve::hooks::RunEnv::default(),
            )
            .await?;
            println!("{platform}: no stack left");
        }
        Ok(())
    })
}

fn events_command(run_dir: &Path, after: u64, once: bool) -> Result<()> {
    if once {
        let journal = std::fs::read_to_string(run_dir.join("journal.jsonl"))
            .context("no journal.jsonl: is this a run folder?")?;
        let mut out = std::io::stdout();
        for line in journal.lines().filter(|l| !l.trim().is_empty()) {
            let entry: soundcheck::run::journal::Entry = serde_json::from_str(line)?;
            if entry.seq > after {
                writeln!(out, "{}", serve::events::summary(&entry))?;
            }
        }
        return Ok(());
    }
    let url = server_url(run_dir)?;
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        let mut response = reqwest::Client::new()
            .get(format!("{url}/events?after={after}"))
            .send()
            .await?
            .error_for_status()?;
        let mut pending = Vec::new();
        let mut out = std::io::stdout();
        // A stopped server ends the stream mid-chunk, which is how a run ends, not an error.
        while let Ok(Some(chunk)) = response.chunk().await {
            pending.extend_from_slice(&chunk);
            while let Some(end) = pending.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = pending.drain(..=end).collect();
                let entry: soundcheck::run::journal::Entry = serde_json::from_slice(&line)?;
                writeln!(out, "{}", serve::events::summary(&entry))?;
                out.flush()?;
            }
        }
        writeln!(out, "the run's server stopped")?;
        Ok(())
    })
}

/// Where `soundcheck attention` keeps the last journal entry it has read, in the run's folder.
const ATTENTION_CURSOR: &str = "attention.cursor";
/// How long `attention` goes on reading after its first line, so things that happen together are told together.
const ATTENTION_SETTLE: std::time::Duration = std::time::Duration::from_secs(2);

/// Waits for the journal to say something the coordinator must act on, prints it and exits (SA-1051). Its place in
/// the journal is saved as it exits, so the next call carries on from there and a call that's killed loses nothing. A
/// start that fails isn't in the journal (the run tested nothing), so that's asked of the server, which stays up to
/// show why.
fn attention_command(run_dir: &Path) -> Result<()> {
    use serve::events::Attention;
    use soundcheck::run::journal::Entry;

    let cursor_file = run_dir.join(ATTENTION_CURSOR);
    let cursor: u64 = std::fs::read_to_string(&cursor_file)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    let mut attention = Attention::default();
    // What was already read still counts: an install that started before the cursor ends after it.
    let journal = std::fs::read_to_string(run_dir.join(soundcheck::run::saved::JOURNAL_FILE))
        .unwrap_or_default();
    for line in journal.lines().filter(|l| !l.trim().is_empty()) {
        let entry: Entry = serde_json::from_str(line)?;

        if entry.seq <= cursor {
            attention.of(&entry);
        }
    }

    let url = server_url(run_dir)?;
    let runtime = tokio::runtime::Runtime::new()?;
    let (last, lines) = runtime.block_on(async {
        let client = reqwest::Client::new();
        // server.json outlives its server, and another run may hold the port by now: its events aren't this run's.
        let summary = async || -> Option<serve::Summary> {
            match client.get(format!("{url}/summary")).send().await {
                Ok(response) => response.json().await.ok(),
                Err(_) => None,
            }
        };
        let here = std::fs::canonicalize(run_dir).unwrap_or_else(|_| run_dir.to_path_buf());

        if summary().await.is_none_or(|s| s.folder != here) {
            bail!(
                "this run's server isn't up; open the run again with `soundcheck run <suite> --open <id>`"
            );
        }

        // With `nudge` the stream also sends a line that isn't an entry whenever the start moves on or fails.
        let mut response = client
            .get(format!("{url}/events?after={cursor}&nudge=true"))
            .send()
            .await
            .context("the run's server isn't up; open the run again with `soundcheck run <suite> --open <id>`")?
            .error_for_status()?;
        let mut pending = Vec::new();
        let mut lines: Vec<String> = Vec::new();
        let mut last = cursor;
        // Asked once the stream is open too, so a start that failed before this call is told, not waited on.
        let mut start_moved = true;
        loop {
            if start_moved {
                start_moved = false;

                if let Some(why) = summary().await.and_then(|s| s.start_failed) {
                    let id = soundcheck::run::saved::read_info(run_dir)
                        .map(|info| info.id)
                        .unwrap_or_default();
                    lines.push(format!(
                        "the run couldn't start: {why}; once that's fixed, start it again with --open {id}"
                    ));
                    // The server only shows why from here on: nothing more will happen.
                    break;
                }
            }

            // Once there's something to say, a short quiet ends the wait; until then it waits as long as it takes.
            let chunk = if lines.is_empty() {
                response.chunk().await
            } else {
                match tokio::time::timeout(ATTENTION_SETTLE, response.chunk()).await {
                    Ok(chunk) => chunk,
                    Err(_) => break,
                }
            };
            // A stopped server ends the stream mid-chunk, which is how a run ends, not an error.
            let Ok(Some(chunk)) = chunk else {
                lines.push("the run's server stopped".to_string());
                break;
            };
            pending.extend_from_slice(&chunk);
            let mut asked = false;
            while let Some(end) = pending.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = pending.drain(..=end).collect();
                let line: serde_json::Value = serde_json::from_slice(&line)?;

                if line.get("event").is_none() {
                    start_moved = true;
                    continue;
                }

                let entry: Entry = serde_json::from_value(line)?;
                last = entry.seq;

                if let Some(line) = attention.of(&entry) {
                    lines.push(line);
                }

                asked |= Attention::may_end_the_work(&entry);
            }

            if !asked {
                continue;
            }

            if let Some(s) = summary().await
                && !s.finished
                && s.left == 0
                && s.side_finds == 0
            {
                lines.push(format!(
                    "every row is filed: verdict {}; go through the findings with the person",
                    s.verdict
                ));
                // Nothing more can happen until the coordinator acts, so there's no quiet to wait out.
                break;
            }
        }
        anyhow::Ok((last, lines))
    })?;
    std::fs::write(&cursor_file, last.to_string())?;
    for line in lines {
        println!("{line}");
    }

    Ok(())
}

/// Frees the port before anything slow happens: a finished run nobody is using, or a reports server, steps down;
/// anything else refuses the run with what holds the port.
fn take_port(port: u16) -> Result<Option<String>> {
    let taken = |port| std::net::TcpStream::connect(("127.0.0.1", port)).is_ok();
    if !taken(port) {
        return Ok(None);
    }

    let response = tokio::runtime::Runtime::new()?.block_on(async {
        let response = reqwest::Client::new()
            .post(format!("http://127.0.0.1:{port}/step-down"))
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await?;
        let status = response.status();
        anyhow::Ok((status, response.text().await?.trim().to_string()))
    });
    let (status, text) = match response {
        Ok(answer) => answer,
        Err(_) => bail!(
            "port {port} is in use by something other than soundcheck; stop it or pass --port"
        ),
    };
    if status == reqwest::StatusCode::CONFLICT {
        bail!("port {port} is held by another run: {text}");
    }

    if !status.is_success() {
        bail!(
            "port {port} is in use by something other than this soundcheck (an older version's server?); stop it or pass --port"
        );
    }

    for _ in 0..50 {
        if !taken(port) {
            return Ok(Some(text));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    bail!("{text}, but port {port} is still in use after 10 s")
}

fn read_journal(run_dir: &Path) -> Result<Vec<soundcheck::run::journal::Entry>> {
    let path = run_dir.join(soundcheck::run::saved::JOURNAL_FILE);
    let journal = std::fs::read_to_string(&path)
        .with_context(|| format!("no {}: is this a run folder?", path.display()))?;
    let mut entries = Vec::new();
    for line in journal.lines().filter(|l| !l.trim().is_empty()) {
        entries.push(serde_json::from_str(line)?);
    }

    Ok(entries)
}

/// What a run's agents cost in all, which is what two runs are compared on: every token its testers and its
/// reviewers read or wrote, cache included, and how long they worked.
#[derive(Default)]
struct WholeRun {
    testers: u64,
    reviewers: u64,
    reviews: u64,
    tester_ms: u64,
    reviewer_ms: u64,
}

impl WholeRun {
    fn of(
        attempts: &[soundcheck::run::usage::AttemptUsage],
        reviews: &[soundcheck::run::usage::ReviewUsage],
    ) -> WholeRun {
        use soundcheck::run::usage::all;

        WholeRun {
            testers: attempts
                .iter()
                .filter_map(|a| a.spent.as_ref().map(all))
                .sum(),
            reviewers: reviews
                .iter()
                .filter_map(|r| r.spent.as_ref().map(all))
                .sum(),
            reviews: reviews.len() as u64,
            tester_ms: attempts.iter().filter_map(|a| a.duration_ms).sum(),
            reviewer_ms: reviews.iter().filter_map(|r| r.duration_ms).sum(),
        }
    }

    fn spent(&self) -> u64 {
        self.testers + self.reviewers
    }
}

/// Each reviewer the server launched, then their total.
fn print_reviews(reviews: &[soundcheck::run::usage::ReviewUsage]) {
    if reviews.is_empty() {
        return;
    }

    let rows: Vec<String> = reviews
        .iter()
        .map(|r| format!("{}@{}", r.spec, r.platform))
        .collect();
    let width = rows.iter().map(String::len).max().unwrap_or(0).max(8);
    println!();
    println!(
        "{:width$}  {:>7}  {:>10}  {:>6}",
        "reviewer", "tokens", "cache read", "time"
    );
    for (row, r) in rows.iter().zip(reviews) {
        println!(
            "{row:width$}  {:>7}  {:>10}  {:>6}{}",
            opt(r.tokens),
            opt(r.spent.map(|s| s.cache_read)),
            duration(r.duration_ms),
            if r.unsettled { "  left unsettled" } else { "" }
        );
    }

    let n = reviews.len() as u64;
    let tokens: u64 = reviews.iter().filter_map(|r| r.tokens).sum();
    let ms: u64 = reviews.iter().filter_map(|r| r.duration_ms).sum();
    println!(
        "{n} reviewers: {tokens} tokens, {} (average {} tokens, {})",
        duration(Some(ms)),
        tokens / n,
        duration(Some(ms / n))
    );
}

fn print_whole_run(whole: &WholeRun) {
    println!();
    println!(
        "whole run: {} tokens spent, cache included (testers {}, reviewers {}); {} of agent time (testers {}, reviewers {})",
        whole.spent(),
        whole.testers,
        whole.reviewers,
        duration(Some(whole.tester_ms + whole.reviewer_ms)),
        duration(Some(whole.tester_ms)),
        duration(Some(whole.reviewer_ms))
    );
}

/// Two runs' totals side by side: unlike the pairs above, this counts every attempt and every reviewer in each run.
fn print_whole_comparison(before: &WholeRun, after: &WholeRun) {
    let change = |b: u64, a: u64| {
        if b == 0 {
            return format!("{b} → {a}");
        }

        format!(
            "{b} → {a} ({:+}%)",
            (a as f64 / b as f64 * 100.0 - 100.0).round()
        )
    };
    println!();
    println!("whole run, every attempt and reviewer:");
    println!(
        "  tokens spent, cache included: {}",
        change(before.spent(), after.spent())
    );
    println!("    testers: {}", change(before.testers, after.testers));
    println!(
        "    reviewers: {} ({} → {} reviews)",
        change(before.reviewers, after.reviewers),
        before.reviews,
        after.reviews
    );
    println!(
        "  agent time: {} → {} (testers {} → {}, reviewers {} → {})",
        duration(Some(before.tester_ms + before.reviewer_ms)),
        duration(Some(after.tester_ms + after.reviewer_ms)),
        duration(Some(before.tester_ms)),
        duration(Some(after.tester_ms)),
        duration(Some(before.reviewer_ms)),
        duration(Some(after.reviewer_ms))
    );

    if before.reviews == 0 || after.reviews == 0 {
        println!(
            "  a run from before 0.4 was reviewed by its coordinator, whose tokens no journal holds, so its reviewers read 0"
        );
    }
}

fn duration(ms: Option<u64>) -> String {
    match ms {
        Some(ms) => format!("{}m{:02}s", ms / 60_000, ms / 1000 % 60),
        None => "-".into(),
    }
}

fn opt(n: Option<u64>) -> String {
    n.map_or("-".into(), |n| n.to_string())
}

/// Always succeeds: a hook that fails would show in the person's session, and a missed hook costs nothing the run
/// can't recover. It prints its JSON reply, if any, on stdout.
fn hook_command(event: &str, port: u16) -> ExitCode {
    let result = tokio::runtime::Runtime::new()
        .map_err(anyhow::Error::from)
        .and_then(|rt| rt.block_on(soundcheck::plugin_hooks::session_start(port)));
    match result {
        Ok(Some(reply)) => println!("{reply}"),
        Ok(None) => {}
        Err(e) => eprintln!("soundcheck: {event} hook: {e:#}"),
    }

    ExitCode::SUCCESS
}

fn usage_command(run_dir: &Path, compare: Option<&Path>) -> Result<()> {
    use soundcheck::run::usage;

    let entries = read_journal(run_dir)?;
    let (attempts, reviews) = (usage::attempts(&entries), usage::reviews(&entries));
    if attempts.is_empty() {
        bail!("{} has no usage recorded", run_dir.display());
    }

    let whole = WholeRun::of(&attempts, &reviews);
    match compare {
        None => {
            print_usage(&attempts);
            print_reviews(&reviews);
            print_whole_run(&whole);
        }
        Some(other) => {
            let before = read_journal(other)?;
            let (attempts_before, reviews_before) =
                (usage::attempts(&before), usage::reviews(&before));
            print_comparison(&attempts_before, &attempts);
            print_whole_comparison(&WholeRun::of(&attempts_before, &reviews_before), &whole);
        }
    }

    Ok(())
}

fn print_usage(attempts: &[soundcheck::run::usage::AttemptUsage]) {
    let width = attempts.iter().map(|a| a.token.len()).max().unwrap_or(0);
    println!(
        "{:width$}  {:>7}  {:>10}  {:>5}  {:>6}  top tools",
        "attempt", "tokens", "cache read", "calls", "time"
    );
    for a in attempts {
        let mut tools: Vec<(&String, &u32)> = a.calls.iter().collect();
        tools.sort_by(|x, y| y.1.cmp(x.1).then(x.0.cmp(y.0)));
        let top: Vec<String> = tools
            .iter()
            .take(4)
            .map(|(t, n)| format!("{t} {n}"))
            .collect();
        println!(
            "{:width$}  {:>7}  {:>10}  {:>5}  {:>6}  {}",
            a.token,
            opt(a.tokens),
            opt(a.spent.map(|s| s.cache_read)),
            a.total_calls(),
            duration(a.duration_ms),
            top.join(", ")
        );
    }

    let n = attempts.len() as u64;
    let tokens: u64 = attempts.iter().filter_map(|a| a.tokens).sum();
    let calls: u64 = attempts.iter().map(|a| u64::from(a.total_calls())).sum();
    let ms: u64 = attempts.iter().filter_map(|a| a.duration_ms).sum();
    println!(
        "{} attempts: {tokens} tokens, {calls} calls, {} (average {} tokens, {} calls, {})",
        n,
        duration(Some(ms)),
        tokens / n,
        calls / n,
        duration(Some(ms / n))
    );
    print_tool_times(attempts);
}

/// Each tool's calls and average time per platform, from attempts that kept their call times.
fn print_tool_times(attempts: &[soundcheck::run::usage::AttemptUsage]) {
    use std::collections::BTreeMap;

    let mut by_tool: BTreeMap<&str, BTreeMap<&str, (u64, u64)>> = BTreeMap::new();
    for a in attempts {
        let platform = a.token.rsplit_once('@').map_or("?", |(_, p)| p);
        for (tool, ms) in &a.call_ms {
            let calls = a.calls.get(tool).copied().unwrap_or(0);
            let entry = by_tool
                .entry(tool)
                .or_default()
                .entry(platform)
                .or_default();
            entry.0 += u64::from(calls);
            entry.1 += ms;
        }
    }
    if by_tool.is_empty() {
        return;
    }

    let mut platforms: Vec<&str> = by_tool.values().flat_map(|p| p.keys().copied()).collect();
    platforms.sort();
    platforms.dedup();
    let mut tools: Vec<_> = by_tool.into_iter().collect();
    tools.sort_by_key(|(_, p)| std::cmp::Reverse(p.values().map(|(_, ms)| ms).sum::<u64>()));

    println!();
    print!("{:14}", "tool");
    for p in &platforms {
        print!("  {:>22}", format!("{p} calls · avg · total"));
    }
    println!();
    for (tool, per) in tools {
        print!("{tool:14}");
        for p in &platforms {
            let cell = match per.get(p) {
                Some(&(calls, ms)) if calls > 0 => format!(
                    "{calls} · {:.1}s · {}",
                    ms as f64 / calls as f64 / 1000.0,
                    duration(Some(ms))
                ),
                _ => "-".into(),
            };
            print!("  {cell:>22}");
        }
        println!();
    }
}

/// `before` and `after` paired by spec and platform, each side's last attempt; a row in only one run is left out.
fn print_comparison(
    before: &[soundcheck::run::usage::AttemptUsage],
    after: &[soundcheck::run::usage::AttemptUsage],
) {
    let last = |attempts: &[soundcheck::run::usage::AttemptUsage]| {
        attempts
            .iter()
            .map(|a| (a.row(), a.clone()))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let (before, after) = (last(before), last(after));
    let pairs: Vec<_> = after
        .iter()
        .filter_map(|(row, a)| before.get(row).map(|b| (row, b, a)))
        .collect();
    if pairs.is_empty() {
        println!("no spec ran on the same platform in both runs");
        return;
    }

    let change = |b: Option<u64>, a: Option<u64>| match (b, a) {
        (Some(b), Some(a)) if b > 0 => {
            format!(
                "{b} → {a} ({:+}%)",
                (a as f64 / b as f64 * 100.0 - 100.0).round()
            )
        }
        _ => format!("{} → {}", opt(b), opt(a)),
    };
    let width = pairs.iter().map(|(r, ..)| r.len()).max().unwrap_or(0);
    println!("{:width$}  tokens / calls / time", "spec");
    let (mut tb, mut ta, mut cb, mut ca, mut db, mut da) = (0, 0, 0, 0, 0, 0);
    for (row, b, a) in &pairs {
        println!(
            "{row:width$}  {} / {} / {} → {}",
            change(b.tokens, a.tokens),
            change(Some(b.total_calls().into()), Some(a.total_calls().into())),
            duration(b.duration_ms),
            duration(a.duration_ms)
        );
        tb += b.tokens.unwrap_or(0);
        ta += a.tokens.unwrap_or(0);
        cb += u64::from(b.total_calls());
        ca += u64::from(a.total_calls());
        db += b.duration_ms.unwrap_or(0);
        da += a.duration_ms.unwrap_or(0);
    }

    println!(
        "{} pairs: {} tokens / {} calls / {} → {}",
        pairs.len(),
        change(Some(tb), Some(ta)),
        change(Some(cb), Some(ca)),
        duration(Some(db)),
        duration(Some(da))
    );
}

/// Usage for a run from before soundcheck recorded it. The TSV has calls only as a total, so they go under `?`.
fn import_usage(run_dir: &Path, tsv: &Path) -> Result<()> {
    if let Ok(url) = server_url(run_dir)
        && tokio::runtime::Runtime::new()?
            .block_on(reqwest::get(&url))
            .is_ok()
    {
        bail!(
            "the run is being served at {url}: stop it first, since the server writes the journal"
        );
    }

    let path = run_dir.join(soundcheck::run::saved::JOURNAL_FILE);
    let (mut journal, entries) = soundcheck::run::journal::Journal::open(&path)?;
    let has_usage = soundcheck::run::usage::attempts(&entries);
    let dispatched: std::collections::BTreeSet<String> = entries
        .iter()
        .filter_map(|e| match &e.event {
            Event::Dispatched { token, .. } => Some(token.clone()),
            _ => None,
        })
        .collect();
    let text =
        std::fs::read_to_string(tsv).with_context(|| format!("can't read {}", tsv.display()))?;
    let mut events = Vec::new();
    for (n, line) in text.lines().enumerate().skip(1) {
        if line.trim().is_empty() {
            continue;
        }

        let cols: Vec<&str> = line.split('\t').collect();
        let [token, tokens, calls, duration_ms] = cols[..] else {
            bail!("{}:{}: expected 4 columns", tsv.display(), n + 1);
        };
        if !dispatched.contains(token) {
            bail!(
                "{}:{}: no attempt {token} in this run",
                tsv.display(),
                n + 1
            );
        }

        if has_usage.iter().any(|a| a.token == token) {
            bail!("{token} already has usage recorded");
        }

        let parse = |s: &str| {
            s.trim()
                .parse::<u64>()
                .with_context(|| format!("{}:{}: not a number: {s}", tsv.display(), n + 1))
        };
        events.push(Event::Usage {
            token: token.into(),
            calls: [("?".to_string(), parse(calls)? as u32)].into(),
            call_ms: Default::default(),
            duration_ms: parse(duration_ms)?,
        });
        events.push(Event::Tokens {
            token: token.into(),
            tokens: parse(tokens)?,
            spent: None,
        });
    }

    let now = serve::now_ms();
    let count = events.len() / 2;
    for event in events {
        journal.append(now, event)?;
    }

    println!("added usage for {count} attempts");
    Ok(())
}

fn server_url(run_dir: &Path) -> Result<String> {
    let info: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(run_dir.join("server.json"))
            .context("no server.json: is the run started?")?,
    )?;
    Ok(info["url"]
        .as_str()
        .context("server.json: url")?
        .to_string())
}

#[derive(Clone, Copy, PartialEq, clap::ValueEnum)]
enum OnOff {
    On,
    Off,
}

fn remote_command(run_dir: &Path, on: bool) -> Result<()> {
    let url = format!("{}/remote", server_url(run_dir)?);
    tokio::runtime::Runtime::new()?.block_on(async {
        // ngrok gets 30 s to open the tunnel.
        let response = reqwest::Client::new()
            .post(&url)
            .timeout(std::time::Duration::from_secs(60))
            .json(&serde_json::json!({ "on": on }))
            .send()
            .await?;
        let status = response.status();

        if !status.is_success() {
            bail!("remote: {}", response.text().await?.trim());
        }

        let reply: serde_json::Value = response.json().await?;
        match reply["url"].as_str() {
            Some(remote) => println!("remote: this run is at {remote} (Google sign-in; read-only)"),
            None => println!("remote: closed"),
        }
        Ok(())
    })
}

fn ready_command(run_dir: &Path, platform: &str, wait: bool) -> Result<()> {
    let url = format!("{}/ready/{platform}", server_url(run_dir)?);
    let started = std::time::Instant::now();
    let mut held = None;
    tokio::runtime::Runtime::new()?.block_on(async {
        let client = reqwest::Client::new();
        loop {
            // A stopped server is an error, so a background wait never outlives its run.
            let response = client.get(&url).send().await?;
            let status = response.status();
            let text = response.text().await?.trim().to_string();
            if status.is_success() {
                match held {
                    Some(why) => println!(
                        "{text} after {} s (held: {why})",
                        started.elapsed().as_secs()
                    ),
                    None => println!("{text}"),
                }
                return Ok(());
            }

            if status != reqwest::StatusCode::CONFLICT {
                bail!("{url}: {status} {text}");
            }

            if !wait {
                bail!("{platform} held: {text}");
            }

            held = Some(text);
            tokio::time::sleep(std::time::Duration::from_millis(serve::READY_POLL_MS)).await;
        }
    })
}

/// How long the page of a run that couldn't start stays up to show why, unless a new run takes the port first.
const FAILED_START_SHOWN_MS: u64 = 10 * 60_000;

/// An error already printed where it happened: the process only exits with failure.
#[derive(Debug)]
struct AlreadySaid;

impl std::fmt::Display for AlreadySaid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("already reported")
    }
}

impl std::error::Error for AlreadySaid {}

/// A preflight check that passed: shown as it happens, and kept for the journal.
fn pass(checks: &mut Vec<String>, check: String) {
    println!("✓ {check}");
    checks.push(check);
}

async fn proxy_command(action: &str, root: &Path, platform: Option<String>) -> Result<String> {
    use soundcheck_driver::proxy;
    let loaded = suite::load(root);
    let config = loaded.config.as_ref().context("no suite.yaml")?;
    let platforms: Vec<Platform> = match platform {
        Some(name) => vec![config.platform(&name).map_err(anyhow::Error::msg)?],
        None if action == "serve" => bail!("each platform has its own proxy: pass --platform"),
        None => config
            .platforms
            .iter()
            .filter(|(_, p)| !p.proxy.is_empty())
            .map(|(name, _)| *name)
            .collect(),
    };
    let mut said = Vec::new();
    for p in platforms {
        let routes = soundcheck::network::routes(config, p)
            .with_context(|| format!("suite.yaml gives {p} no proxy routes"))?;
        let socket = proxy::socket_path(&routes);
        let answer = match action {
            "serve" => {
                if proxy::command(&socket, "status").await.is_ok() {
                    bail!("the proxy is already running ({})", socket.display());
                }
                proxy::serve(&routes, &socket).await?;
                "stopped".to_string()
            }
            "status" => proxy::command(&socket, "status")
                .await
                .unwrap_or_else(|_| "not running".into()),
            _ => proxy::command(&socket, "stop")
                .await
                .unwrap_or_else(|_| "not running".into()),
        };
        said.push(format!("{p}: {answer}"));
    }
    Ok(said.join("\n"))
}
