use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use clap::Subcommand;
use innos_ui_client::{DeployPlan, DeployRelease, DeploySource, Deployment, NewToken, PlanReply};
use innterm::{
    Progress, Table, accent, bold, dim, done, green, heading, next, note, red, step, warn, yellow,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    saved::{Access, Saved},
    server::Server,
    services::status,
    show::{self, ago, confirm, date},
};

const EVERY: Duration = Duration::from_secs(2);
const PROJECT_FILE: &str = "innos.toml";

#[derive(clap::Args)]
pub struct File {
    /// The deploy file, or innos.toml with --project
    file: Option<PathBuf>,
    /// Deploys a project of its own beside the cluster's file
    #[arg(long)]
    project: Option<String>,
    /// Uses the file's settings for an environment, like staging, and deploys it as <project>-<environment>
    #[arg(long, requires = "project")]
    environment: Option<String>,
}

impl File {
    fn target(&self) -> Option<String> {
        let project = self.project.as_ref()?;
        Some(match &self.environment {
            Some(environment) => format!("{project}-{environment}"),
            None => project.clone(),
        })
    }

    fn body(&self, source: &str) -> Value {
        match &self.environment {
            Some(environment) => json!({ "source": source, "environment": environment }),
            None => json!({ "source": source }),
        }
    }
}

fn unchecked(mut body: Value, skip: bool) -> Value {
    if skip {
        body["skip_checks"] = true.into();
    }
    body
}

#[derive(clap::Args)]
pub struct Apply {
    #[command(flatten)]
    file: File,
    /// Applies it without asking
    #[arg(long, short)]
    yes: bool,
    /// Returns right away instead of following the deploy
    #[arg(long)]
    detach: bool,
    /// Deploys without asking the file's checks, which only an admin can do
    #[arg(long)]
    skip_checks: bool,
}

#[derive(clap::Args)]
pub struct RunJob {
    pub job: String,
    /// Runs it several times, each with its own number in INNOS_RUN_NUMBER
    #[arg(long)]
    count: Option<u16>,
    /// Gives the run that's already there if it was started with the same key
    #[arg(long)]
    key: Option<String>,
    /// A variable for this run, like SIZE=large
    #[arg(long = "env", short, value_name = "NAME=VALUE")]
    env: Vec<String>,
    /// Returns right away instead of waiting for it
    #[arg(long)]
    detach: bool,
    /// What to add to the job's command, after --
    #[arg(last = true)]
    args: Vec<String>,
}

impl RunJob {
    fn plain(&self) -> bool {
        self.count.is_none() && self.key.is_none() && self.env.is_empty() && self.args.is_empty()
    }

    fn body(&self) -> Result<Value> {
        let mut env = BTreeMap::new();
        for pair in &self.env {
            let (name, value) = pair
                .split_once('=')
                .with_context(|| format!("write a variable like NAME=value, not {pair}"))?;
            env.insert(name, value);
        }
        Ok(json!({ "args": self.args, "env": env, "key": self.key, "count": self.count }))
    }
}

#[derive(Subcommand)]
pub enum Deploy {
    /// Shows what's deployed, what's waiting and any problems
    Status,
    /// Shows what a deploy file would change
    Plan(File),
    /// Applies a deploy file
    Apply(Apply),
    /// Follows the newest deploy until it's finished
    Watch,
    /// Lists past deploys
    History,
    /// Prints the deploy file that's applied
    File,
    /// Deploys the commit that's waiting
    Approve {
        #[arg(long, short)]
        yes: bool,
    },
    /// Leaves out the commit that's waiting
    Skip,
    /// Goes on with deploys that were held
    Resume,
    /// Goes back to an earlier deploy
    Rollback {
        /// Its number in `inn os deploy history`, instead of the last one that worked
        id: Option<i64>,
        #[arg(long, short)]
        yes: bool,
        /// Goes back without asking the file's checks, which only an admin can do
        #[arg(long)]
        skip_checks: bool,
    },
    /// Stops managing services from a deploy file, leaving them running
    Stop {
        #[arg(long, short)]
        yes: bool,
    },
    /// Removes a project and its services
    RemoveProject {
        project: String,
        #[arg(long, short)]
        yes: bool,
    },
    /// Lets another GitHub repository deploy a project
    ForgetRepository {
        project: String,
        #[arg(long, short)]
        yes: bool,
    },
    /// Deploys from a git repository
    Git {
        #[command(subcommand)]
        command: Git,
    },
    /// Lists jobs and migrations
    Jobs,
    /// Runs a job now
    Run(RunJob),
    /// Lists a job's runs
    Runs { job: String },
    /// Stops a run of a job, or takes it out of the line
    StopRun {
        job: String,
        /// Its id in `inn os deploy runs`
        id: String,
    },
}

#[derive(Subcommand)]
pub enum Git {
    /// Deploys from a repository
    Connect {
        /// Like https://github.com/acme/infra.git or git@github.com:acme/infra.git
        url: String,
        #[arg(long, default_value = "main")]
        branch: String,
        /// The deploy file's path in the repository
        #[arg(long, default_value = "deploy.toml")]
        path: String,
        /// Uses an access token, asked for or read from stdin
        #[arg(long)]
        token: bool,
        /// Waits for you to approve each commit
        #[arg(long)]
        approve: bool,
    },
    /// Prints the deploy key to add to the repository
    Key,
    /// Checks for new commits now
    Pull,
    /// Sets whether each commit waits for your approval
    Approval {
        #[arg(value_parser = clap::builder::BoolishValueParser::new(), action = clap::ArgAction::Set)]
        on: bool,
    },
    /// Stops deploying from the repository
    Disconnect,
}

#[derive(Deserialize, serde::Serialize)]
struct Jobs {
    jobs: Vec<Job>,
}

#[derive(Deserialize, serde::Serialize)]
struct Job {
    name: String,
    schedule: Option<String>,
    timezone: Option<String>,
    next: Option<i64>,
    #[serde(default)]
    waiting: usize,
    #[serde(default)]
    runs: Vec<Run>,
}

#[derive(Deserialize)]
struct Asked {
    runs: Vec<QueuedRun>,
}

#[derive(Deserialize, serde::Serialize)]
struct QueuedRun {
    id: String,
    status: String,
    attempt: u16,
    key: Option<String>,
    args: Vec<String>,
    number: Option<u16>,
    count: Option<u16>,
    server: Option<String>,
    queued_at: i64,
    finished_at: Option<i64>,
    exit: Option<i64>,
    error: Option<String>,
    log: String,
}

fn over(status: &str) -> bool {
    !["waiting", "pending", "running"].contains(&status)
}

#[derive(Deserialize, serde::Serialize, Clone)]
struct Run {
    id: String,
    fired_at: i64,
    status: String,
    error: Option<String>,
    #[serde(default)]
    log: String,
}

fn label(status: &str) -> String {
    let text = status.replace('_', " ");
    match status {
        "succeeded" => green(text).to_string(),
        "waiting" | "pending" | "running" => yellow(text).to_string(),
        "skipped" | "stopped" => dim(text).to_string(),
        _ => red(text).to_string(),
    }
}

pub async fn view(server: &Server) -> Result<Deployment> {
    Ok(match server.developer {
        true => server.get("/dev/deploy").await?,
        false => server.deployment().await?,
    })
}

fn show_plan(plan: &DeployPlan) {
    for step in &plan.steps {
        let mark = match step.kind.as_str() {
            "install" => green("+").to_string(),
            "remove" => red("-").to_string(),
            _ => yellow("~").to_string(),
        };
        innterm::println!("  {mark} {}", step.text);
    }
    for note in &plan.notes {
        innterm::println!("  {} {}: {}", yellow("!"), note.service, note.text);
    }
}

fn read(file: &File) -> Result<(String, String)> {
    let path = match (&file.file, &file.project) {
        (Some(path), _) => path.clone(),
        (None, Some(_)) => PROJECT_FILE.into(),
        (None, None) => bail!("say which file to deploy, like: inn os plan deploy.toml"),
    };
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    if name == PROJECT_FILE && file.project.is_none() {
        warn(format!(
            "{PROJECT_FILE} is usually one project's file. This plans it as the whole cluster's. Use {} for a project.",
            accent("--project <name>")
        ));
    }
    let source = std::fs::read_to_string(&path)
        .with_context(|| format!("couldn't read {}", path.display()))?;
    Ok((source, name))
}

/// Servers from before roles only take developer tokens for projects, so someone who's signed in to one uses a token that lasts for this command.
async fn as_developer<T>(
    server: &Server,
    work: impl AsyncFnOnce(&Server) -> Result<T>,
) -> Result<T> {
    if server.developer || server.status().await?.reach.is_some() {
        return work(server).await;
    }
    let made: NewToken = server.create_dev_token("inn, for one command").await?;
    let developer = server.with_access(Access::Developer { token: made.secret });
    let result = match developer {
        Ok(developer) => work(&developer).await,
        Err(error) => Err(error),
    };
    if server.delete_dev_token(&made.token.id).await.is_err() {
        warn(
            "Couldn't delete the token made for this. Delete \"inn, for one command\" with: inn os tokens delete",
        );
    }
    result
}

async fn plan(server: &Server, source: &str, file: &File) -> Result<DeployPlan> {
    let path = match file.target() {
        Some(project) => format!("/dev/projects/{}/plan", crate::logs::encode(&project)),
        None if server.developer => "/dev/deploy/plan".into(),
        None => "/deploy/plan".into(),
    };
    let reply: PlanReply = server.post(&path, file.body(source)).await?;
    Ok(reply.plan)
}

pub async fn plan_file(server: &Server, file: File, json: bool) -> Result<()> {
    let (source, _) = read(&file)?;
    let plan = match &file.project {
        Some(_) => as_developer(server, async |server| plan(server, &source, &file).await).await?,
        None => plan(server, &source, &file).await?,
    };
    if json {
        return show::json(&plan);
    }
    show_plan(&plan);
    if plan.steps.is_empty() && plan.notes.is_empty() {
        done(format!("{} already matches the file", server.name));
    }
    Ok(())
}

pub async fn apply(server: &Server, args: Apply) -> Result<()> {
    let (source, name) = read(&args.file)?;
    if let Some(project) = args.file.target() {
        return as_developer(server, async |server| {
            apply_project(server, &args, &source, &project).await
        })
        .await;
    }
    let plan = plan(server, &source, &args.file).await?;
    show_plan(&plan);
    if plan.steps.is_empty() && plan.notes.is_empty() {
        note(format!("{} already matches the file", server.name));
    }
    let before = view(server).await?;
    if let Some(DeploySource::Git { url, .. }) = &before.source {
        warn(format!(
            "This cluster deploys from {url}. Applying a file stops that."
        ));
    }
    confirm(args.yes, &format!("Apply it to {}?", server.name))?;
    let path = if server.developer {
        "/dev/deploy"
    } else {
        "/deploy"
    };
    let now: Deployment = server
        .put(
            path,
            unchecked(json!({ "source": source, "name": name }), args.skip_checks),
        )
        .await?;
    if args.detach {
        done("Applied. Follow it with: inn os deploy watch");
        return Ok(());
    }
    let release = now.history.first().map(|release| release.id);
    follow(server, release).await
}

async fn apply_project(server: &Server, args: &Apply, source: &str, project: &str) -> Result<()> {
    let plan = plan(server, source, &args.file).await?;
    show_plan(&plan);
    confirm(args.yes, &format!("Deploy {project} to {}?", server.name))?;
    let path = format!("/dev/projects/{}", crate::logs::encode(project));
    let body = unchecked(args.file.body(source), args.skip_checks);
    let _: Value = server.put(&path, body).await?;
    if args.detach {
        done(format!(
            "Deploying {project}. Follow it with: inn os deploy watch"
        ));
        return Ok(());
    }
    let release = view(server)
        .await?
        .history
        .first()
        .map(|release| release.id);
    follow(server, release).await
}

/// Follows a deploy, telling about each change and failure once. Stopping it doesn't stop the deploy.
async fn follow(server: &Server, id: Option<i64>) -> Result<()> {
    let Some(id) = id else {
        done("There's nothing deployed yet");
        return Ok(());
    };
    let mut shown: Option<(String, Progress)> = None;
    let mut told = BTreeSet::new();
    let mut misses = 0;
    loop {
        let now = match view(server).await {
            Ok(now) => now,
            Err(error) if misses < 15 && error.is::<innos_ui_client::ApiError>() => {
                misses += 1;
                tokio::time::sleep(EVERY).await;
                continue;
            }
            Err(error) => return Err(error),
        };
        misses = 0;
        let release = now
            .history
            .iter()
            .find(|r| r.id == id)
            .context("that deploy isn't in the history anymore")?;
        let problems = now
            .activity
            .as_ref()
            .map(|activity| activity.failures.clone())
            .unwrap_or_default();
        let new: Vec<_> = problems
            .into_iter()
            .filter(|problem| told.insert(problem.clone()))
            .collect();
        if !new.is_empty() {
            drop(shown.take());
            for (service, problem) in new {
                warn(format!("{service}: {problem}"));
            }
        }
        match release.status.as_str() {
            "deploying" => {}
            "done" => {
                drop(shown);
                done(format!(
                    "Deployed {}",
                    release
                        .title
                        .trim_start_matches("Uploaded ")
                        .trim_start_matches("Deployed ")
                ));
                return Ok(());
            }
            "replaced" => {
                drop(shown);
                note("A newer deploy took over from this one");
                return Ok(());
            }
            _ => {
                drop(shown);
                bail!(
                    "the deploy failed: {}",
                    release.error.as_deref().unwrap_or("no reason was given")
                );
            }
        }
        let working = now
            .activity
            .as_ref()
            .and_then(|activity| activity.working_on.clone());
        let text = working
            .or_else(|| now.plan.steps.first().map(|step| step.text.clone()))
            .unwrap_or_else(|| "Checking that everything runs".into());
        if shown.as_ref().is_none_or(|(old, _)| *old != text) {
            drop(shown.take());
            shown = Some((text.clone(), Progress::start(&text)));
        }
        tokio::time::sleep(EVERY).await;
    }
}

fn release_status(release: &DeployRelease) -> String {
    match release.status.as_str() {
        "done" => green("done").to_string(),
        "deploying" => yellow("deploying").to_string(),
        "failed" => red("failed").to_string(),
        other => dim(other).to_string(),
    }
}

async fn overview(server: &Server, json: bool) -> Result<()> {
    let now = view(server).await?;
    if json {
        return show::json(&now);
    }
    match &now.source {
        Some(DeploySource::Git {
            url,
            branch,
            commit,
            ..
        }) => {
            let commit = commit
                .as_deref()
                .map_or("nothing yet", |commit| commit.get(..8).unwrap_or(commit));
            step(format!(
                "Deploys from {} on {branch}, now at {}",
                accent(url),
                bold(commit)
            ));
        }
        Some(DeploySource::Upload {
            name,
            applied_at,
            by,
        }) => step(format!(
            "Deployed from {}{}{}",
            accent(name),
            by.as_ref()
                .map(|by| format!(" by {by}"))
                .unwrap_or_default(),
            applied_at
                .map(|at| format!(", {}", ago(at)))
                .unwrap_or_default()
        )),
        None => {
            note("Nothing is deployed from a file yet");
            next(format!(
                "Deploy one with {}",
                accent("inn os apply deploy.toml")
            ));
            return Ok(());
        }
    }
    if !now.items.is_empty() {
        let mut table = Table::new(["Service", "From", "Servers"]);
        for item in &now.items {
            let servers: Vec<_> = item
                .servers
                .iter()
                .map(|s| match (s.up, &s.status) {
                    (false, _) => format!("{} {}", s.name, red("offline")),
                    (true, Some(now)) => match s.copies_running() {
                        copies @ 2.. => format!("{} {} ({copies} copies)", s.name, status(now)),
                        _ => format!("{} {}", s.name, status(now)),
                    },
                    (true, None) => format!("{} {}", s.name, yellow("missing")),
                })
                .collect();
            table.row([&accent(&item.name), &item.from, &servers.join(", ")]);
        }
        table.print();
    }
    let limited: Vec<_> = now.projects.iter().filter(|(_, project)| !project.limits.is_empty()).collect();
    if !limited.is_empty() {
        heading("Limits");
        let mut table = Table::new(["Project", "What it may use"]);
        for (name, project) in limited {
            table.row([&accent(name), &project.limits.join("; ")]);
        }
        table.print();
    }
    if !now.plan.steps.is_empty() {
        heading("Still to do");
        show_plan(&now.plan);
    }
    for (service, problem) in now.activity.iter().flat_map(|activity| &activity.failures) {
        warn(format!("{service}: {problem}"));
    }
    for vault in &now.vaults.services {
        let missing: Vec<_> = vault
            .needs
            .iter()
            .filter(|need| need.from.is_none())
            .map(|need| need.name.as_str())
            .collect();
        if !missing.is_empty() && !vault.removed {
            warn(format!(
                "{} is waiting for {}",
                vault.service,
                show::list(missing)
            ));
        }
    }
    if let Some(waiting) = &now.waiting {
        heading(format!("Waiting for approval: {}", waiting.title));
        show_plan(&waiting.plan);
        next(format!(
            "{} or {}",
            accent("inn os deploy approve"),
            accent("inn os deploy skip")
        ));
    }
    if now.held {
        next(format!(
            "Deploys are held. Go on with {}",
            accent("inn os deploy resume")
        ));
    }
    Ok(())
}

async fn git(server: &Server, command: Git) -> Result<()> {
    match command {
        Git::Connect {
            url,
            branch,
            path,
            token,
            approve,
        } => {
            let ssh = !url.contains("://") || url.starts_with("ssh://");
            let (access, token) = match token {
                true => (
                    "token",
                    Some(crate::secrets::hidden_value("Access token:")?),
                ),
                false if ssh => ("key", None),
                false => ("public", None),
            };
            if ssh && server.deployment().await?.key.is_none() {
                bail!(
                    "make a deploy key first and add it to the repository, with: inn os deploy git key"
                );
            }
            server.deploy_settings(approve).await?;
            server
                .connect_git(&url, &branch, &path, access, token.as_deref())
                .await?;
            done(format!("{} deploys from {url} on {branch}", server.name));
        }
        Git::Key => {
            let key = match server.deployment().await?.key {
                Some(key) => key,
                None => server.deploy_key().await?.key,
            };
            println!("{key}");
            note("Add it to the repository as a read-only deploy key");
        }
        Git::Pull => {
            let now = server.pull_deploy().await?;
            if let Some(error) = now
                .activity
                .and_then(|activity| activity.git)
                .and_then(|git| git.error)
            {
                bail!("{error}");
            }
            match now.waiting {
                Some(waiting) => done(format!("{} is waiting for approval", waiting.title)),
                None => return follow(server, now.history.first().map(|release| release.id)).await,
            }
        }
        Git::Approval { on } => {
            server.deploy_settings(on).await?;
            done(match on {
                true => "New commits wait for your approval",
                false => "New commits deploy right away",
            });
        }
        Git::Disconnect => {
            server.disconnect_git().await?;
            done("Stopped deploying from the repository. Services keep running.");
        }
    }
    Ok(())
}

async fn run_job(server: &Server, job: &str) -> Result<()> {
    let name = crate::logs::encode(job);
    let started: Run = server
        .post(&format!("/deploy/jobs/{name}/run"), json!({}))
        .await?;
    let working = Progress::start(format!("Running {job}"));
    let run = loop {
        tokio::time::sleep(EVERY).await;
        let jobs: Jobs = server.get("/deploy/jobs").await?;
        let run = jobs
            .jobs
            .into_iter()
            .find(|j| j.name == job)
            .and_then(|j| j.runs.into_iter().find(|r| r.id == started.id));
        match run {
            Some(run) if over(&run.status) => break run,
            Some(_) => {}
            None => bail!("that run isn't in the job's history anymore"),
        }
    };
    drop(working);
    if !run.log.is_empty() {
        println!("{}", run.log.trim_end());
    }
    match run.status.as_str() {
        "succeeded" => done(format!("{job} finished")),
        other => bail!(
            "{job} {}: {}",
            other.replace('_', " "),
            run.error.as_deref().unwrap_or("see its log above")
        ),
    }
    Ok(())
}

fn runs_path(job: &str) -> String {
    format!("/v1/jobs/{}/runs", crate::logs::encode(job))
}

/// Starts runs with something of their own and follows them all.
async fn queue_runs(server: &Server, asked: &RunJob) -> Result<()> {
    let path = runs_path(&asked.job);
    let Asked { runs } = server.post(&path, asked.body()?).await?;
    let all = runs.len();
    if asked.detach {
        let ids: Vec<_> = runs.iter().map(|run| run.id.as_str()).collect();
        done(format!("Started {}", ids.join(", ")));
        return Ok(());
    }
    let mut left: Vec<String> = runs.into_iter().map(|run| run.id).collect();
    let mut failed = Vec::new();
    let mut working = None;
    while !left.is_empty() {
        if working.is_none() {
            working = Some(Progress::start(match all {
                1 => format!("Running {}", asked.job),
                _ => format!("Running {}, {} of {all} left", asked.job, left.len()),
            }));
        }
        tokio::time::sleep(EVERY).await;
        let mut waiting = Vec::new();
        for id in left {
            let run: QueuedRun = server.get(&format!("{path}/{id}")).await?;
            if !over(&run.status) {
                waiting.push(id);
                continue;
            }
            drop(working.take());
            if all > 1 {
                heading(format!(
                    "Run {} {}",
                    run.number.unwrap_or_default(),
                    label(&run.status)
                ));
            }
            if !run.log.is_empty() {
                println!("{}", run.log.trim_end());
            }
            if run.status != "succeeded" {
                let why = run.error.unwrap_or_else(|| "see its log above".into());
                failed.push(format!("{}: {why}", run.status.replace('_', " ")));
            }
        }
        left = waiting;
    }
    drop(working);
    match failed.as_slice() {
        [] => done(format!("{} finished", asked.job)),
        [why] if all == 1 => bail!("{} {why}", asked.job),
        _ => bail!("{} of {all} runs didn't succeed", failed.len()),
    }
    Ok(())
}

async fn list_runs(server: &Server, job: &str, json: bool) -> Result<()> {
    let runs: Vec<QueuedRun> = server.get(&runs_path(job)).await?;
    if json {
        return show::json(&runs);
    }
    let mut table = Table::new(["Run", "Status", "Started", "Server", "What"]);
    for run in &runs {
        let attempt = match run.attempt {
            0 | 1 => String::new(),
            tries => format!(" (attempt {tries})"),
        };
        let number = match (run.number, run.count) {
            (Some(number), Some(count)) => format!("{number} of {count} "),
            _ => String::new(),
        };
        table.row([
            &accent(&run.id),
            &format!("{}{attempt}", label(&run.status)),
            &ago(run.queued_at),
            &run.server.as_deref().unwrap_or("-"),
            &format!("{number}{}", run.args.join(" ")),
        ]);
    }
    table.print();
    Ok(())
}

pub async fn run(server: &Server, command: Option<Deploy>, json: bool) -> Result<()> {
    match command.unwrap_or(Deploy::Status) {
        Deploy::Status => overview(server, json).await?,
        Deploy::Plan(file) => plan_file(server, file, json).await?,
        Deploy::Apply(args) => apply(server, args).await?,
        Deploy::Watch => {
            let newest = view(server)
                .await?
                .history
                .first()
                .map(|release| release.id);
            follow(server, newest).await?;
        }
        Deploy::History => {
            let now = view(server).await?;
            if json {
                return show::json(&now.history);
            }
            let mut table = Table::new(["#", "When", "Status", "What", "By"]);
            for release in &now.history {
                let author = release.author.as_ref().filter(|_| release.rollback_of.is_none());
                table.row([
                    &release.id,
                    &date(release.at),
                    &release_status(release),
                    &accent(&release.title),
                    author.unwrap_or(&release.by),
                ]);
            }
            table.print();
        }
        Deploy::File => match view(server).await?.file {
            Some(file) => print!("{file}"),
            None => bail!("nothing is deployed from a file yet"),
        },
        Deploy::Approve { yes } => {
            let waiting = server
                .deployment()
                .await?
                .waiting
                .context("no commit is waiting for approval")?;
            show_plan(&waiting.plan);
            confirm(yes, &format!("Deploy \"{}\"?", waiting.title))?;
            let now = server.approve_deploy().await?;
            follow(server, now.history.first().map(|release| release.id)).await?;
        }
        Deploy::Skip => {
            server.skip_deploy().await?;
            done("Skipped it. The next commit is offered as usual.");
        }
        Deploy::Resume => {
            server.resume_deploy().await?;
            done("Deploys go on");
        }
        Deploy::Rollback {
            id,
            yes,
            skip_checks,
        } => {
            let history = server.deployment().await?.history;
            let to = match id {
                Some(id) => history.iter().find(|r| r.id == id),
                None => history
                    .iter()
                    .skip(1)
                    .find(|r| ["done", "replaced"].contains(&r.status.as_str())),
            };
            let to = to.ok_or_else(|| {
                anyhow!(
                    "there's no such deploy to go back to. See them with: inn os deploy history"
                )
            })?;
            confirm(
                yes,
                &format!("Go back to \"{}\" from {}?", to.title, date(to.at)),
            )?;
            let body = unchecked(json!({ "id": to.id }), skip_checks);
            let now: Deployment = server.post("/deploy/rollback", body).await?;
            follow(server, now.history.first().map(|release| release.id)).await?;
        }
        Deploy::Stop { yes } => {
            confirm(
                yes,
                &format!(
                    "Stop managing {}'s services from a deploy file? They keep running.",
                    server.name
                ),
            )?;
            server.stop_deploy().await?;
            done("Stopped. Services keep running.");
        }
        Deploy::RemoveProject { project, yes } => {
            confirm(
                yes,
                &format!("Remove {project} and its services from {}?", server.name),
            )?;
            let path = format!("/dev/projects/{}", crate::logs::encode(&project));
            as_developer(server, async |server| {
                Ok(server.delete::<Value>(&path).await?)
            })
            .await?;
            done(format!("Removed {project}"));
        }
        Deploy::ForgetRepository { project, yes } => {
            confirm(
                yes,
                &format!(
                    "Forget which GitHub repository deploys {project}? The next trusted one named {project} takes it over."
                ),
            )?;
            let path = format!("/dev/projects/{}/repository", crate::logs::encode(&project));
            as_developer(server, async |server| {
                Ok(server.delete::<Value>(&path).await?)
            })
            .await?;
            done(format!("Forgot {project}'s repository"));
        }
        Deploy::Git { command } => git(server, command).await?,
        Deploy::Jobs => {
            let jobs: Jobs = server.get("/deploy/jobs").await?;
            if json {
                return show::json(&jobs);
            }
            let mut table = Table::new(["Job", "Schedule", "Next", "Last run"]);
            for job in &jobs.jobs {
                let mut last = job.runs.first().map_or_else(
                    || "-".into(),
                    |run| format!("{} {}", label(&run.status), ago(run.fired_at)),
                );
                if job.waiting > 0 {
                    last.push_str(&format!(", {} waiting", job.waiting));
                }
                let schedule = match (&job.schedule, &job.timezone) {
                    (Some(cron), Some(zone)) => format!("{cron} {}", dim(zone)),
                    (Some(cron), None) => cron.clone(),
                    _ => "before a deploy, or by hand".into(),
                };
                table.row([
                    &accent(&job.name),
                    &schedule,
                    &job.next.map_or("-".into(), date),
                    &last,
                ]);
            }
            table.print();
        }
        Deploy::Run(mut asked) => {
            crate::names::meant(server, [&mut asked.job]).await?;
            match asked.plain() && !asked.detach {
                true => run_job(server, &asked.job).await?,
                false => queue_runs(server, &asked).await?,
            }
        }
        Deploy::Runs { mut job } => {
            crate::names::meant(server, [&mut job]).await?;
            list_runs(server, &job, json).await?;
        }
        Deploy::StopRun { mut job, id } => {
            crate::names::meant(server, [&mut job]).await?;
            let path = format!("{}/{}", runs_path(&job), crate::logs::encode(&id));
            let _: QueuedRun = server.delete(&path).await?;
            done(format!("Stopped {id}"));
        }
    }
    Ok(())
}

impl Server {
    fn with_access(&self, access: Access) -> Result<Self> {
        Self::new(
            Saved {
                name: self.name.clone(),
                address: self.address.clone(),
                fingerprint: self.fingerprint.clone(),
                access,
            },
            false,
        )
    }
}
