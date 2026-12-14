//! Subcommands that work on the data directory directly (no running server needed):
//! they embed the service the same way the server does, minus the listeners.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::{Args, Subcommand};
use corvid_core::Source;
use corvid_proxy::{CertificateAuthority, Proxy};
use corvid_service::{Connection, ReplaySettings, Service};
use corvid_store::{FindingArgs, Workspace};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

#[derive(Args, Clone)]
pub struct ProjectOpt {
    /// Project name or id (default: the last selected project).
    #[arg(long, short = 'p')]
    pub project: Option<String>,
}

#[derive(Subcommand)]
pub enum Offline {
    /// Send a raw HTTP request (file or `-` for stdin) and print the response.
    Send {
        /// File with the raw request, or `-` for stdin.
        file: String,
        #[arg(long)]
        host: String,
        #[arg(long, default_value_t = 80)]
        port: u16,
        /// Connect over TLS.
        #[arg(long)]
        tls: bool,
        #[command(flatten)]
        project: ProjectOpt,
    },
    /// Export data: `har` (requests) or `findings` (JSON).
    Export {
        #[command(subcommand)]
        what: ExportKind,
    },
    /// Import data: `har` into the project history.
    Import {
        #[command(subcommand)]
        what: ImportKind,
    },
    /// List findings.
    Findings {
        /// Only this severity (info, low, medium, high, critical).
        #[arg(long)]
        severity: Option<String>,
        #[command(flatten)]
        project: ProjectOpt,
    },
    /// Project bundles (`.corvid` files).
    Project {
        #[command(subcommand)]
        action: ProjectAction,
    },
}

#[derive(Subcommand)]
pub enum ExportKind {
    /// Export requests as HAR 1.2.
    Har {
        #[command(flatten)]
        project: ProjectOpt,
        /// Output file (default: stdout).
        #[arg(long)]
        out: Option<PathBuf>,
        /// HTTPQL filter.
        #[arg(long)]
        filter: Option<String>,
    },
    /// Export findings as JSON.
    Findings {
        #[command(flatten)]
        project: ProjectOpt,
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long)]
        severity: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum ImportKind {
    /// Import a HAR file into the project history.
    Har {
        file: PathBuf,
        #[command(flatten)]
        project: ProjectOpt,
    },
}

#[derive(Subcommand)]
pub enum ProjectAction {
    /// Export a project to a portable `.corvid` file.
    Export {
        #[command(flatten)]
        project: ProjectOpt,
        #[arg(long)]
        out: PathBuf,
    },
    /// Import a `.corvid` file as a new project.
    Import {
        file: PathBuf,
        /// Name for the new project (default: the bundle's name).
        #[arg(long)]
        name: Option<String>,
    },
}

async fn open(data_path: &Path, project: &ProjectOpt) -> Res<Arc<Service>> {
    let workspace = Arc::new(Workspace::open(data_path).await?);
    workspace.restore_or_default().await?;
    let ca = Arc::new(CertificateAuthority::load_or_create(&data_path.join("ca"))?);
    let proxy = Proxy::new(workspace.clone(), ca);
    let service = Service::new(workspace.clone(), proxy);
    if let Some(wanted) = &project.project {
        let id = resolve_project(&workspace, wanted).await?;
        service.select_project(&id).await?;
    }
    Ok(service)
}

async fn resolve_project(ws: &Workspace, wanted: &str) -> Res<String> {
    let all = ws.projects().await?;
    all.iter()
        .find(|p| p.id == wanted)
        .or_else(|| all.iter().find(|p| p.name == wanted))
        .map(|p| p.id.clone())
        .ok_or_else(|| format!("no project named or with id {wanted:?}").into())
}

fn write_out(out: &Option<PathBuf>, data: &[u8]) -> Res<()> {
    match out {
        Some(p) => std::fs::write(p, data)?,
        None => std::io::stdout().write_all(data)?,
    }
    Ok(())
}

async fn findings_json(
    svc: &Service,
    severity: Option<String>,
) -> Res<(Vec<serde_json::Value>, i64)> {
    let p = svc.project().await?;
    let page = p
        .findings(&FindingArgs {
            first: Some(5000),
            severity,
            ..Default::default()
        })
        .await?;
    let rows = page
        .items
        .into_iter()
        .map(|(_, f)| {
            serde_json::json!({
                "id": f.id, "requestId": f.request_id, "title": f.title, "description": f.description,
                "reporter": f.reporter, "host": f.host, "path": f.path, "severity": f.severity,
                "status": f.status, "hidden": f.hidden, "createdAt": f.created_at,
            })
        })
        .collect();
    Ok((rows, page.count))
}

pub async fn run(data_path: PathBuf, cmd: Offline) -> Res<()> {
    match cmd {
        Offline::Send {
            file,
            host,
            port,
            tls,
            project,
        } => {
            let svc = open(&data_path, &project).await?;
            let mut text = Vec::new();
            if file == "-" {
                std::io::stdin().read_to_end(&mut text)?;
            } else {
                text = std::fs::read(&file)?;
            }
            // Editor-style text (LF line endings) is normalised; the body is kept as is.
            let raw = corvid_core::http::from_editor(&String::from_utf8_lossy(&text));
            let conn = Connection {
                host,
                port,
                is_tls: tls,
                sni: None,
            };
            let sent = svc
                .send_raw(&conn, raw, Source::Replay, &ReplaySettings::default())
                .await?;
            if let Some(e) = sent.error {
                return Err(format!("request failed: {e}").into());
            }
            eprintln!(
                "-- request #{} ({} ms)",
                sent.request_id.unwrap_or(0),
                sent.roundtrip_ms
            );
            write_out(&None, &sent.response.unwrap_or_default())?;
        }
        Offline::Export {
            what:
                ExportKind::Har {
                    project,
                    out,
                    filter,
                },
        } => {
            let svc = open(&data_path, &project).await?;
            let (har, n) = svc.export_har(filter.as_deref(), None).await?;
            write_out(&out, har.as_bytes())?;
            eprintln!("exported {n} request(s)");
        }
        Offline::Export {
            what:
                ExportKind::Findings {
                    project,
                    out,
                    severity,
                },
        } => {
            let svc = open(&data_path, &project).await?;
            let (rows, _) = findings_json(&svc, severity).await?;
            write_out(&out, serde_json::to_string_pretty(&rows)?.as_bytes())?;
            eprintln!("exported {} finding(s)", rows.len());
        }
        Offline::Import {
            what: ImportKind::Har { file, project },
        } => {
            let svc = open(&data_path, &project).await?;
            let n = svc.import_har(&std::fs::read(&file)?).await?;
            println!("imported {n} request(s)");
        }
        Offline::Findings { severity, project } => {
            let svc = open(&data_path, &project).await?;
            let (rows, total) = findings_json(&svc, severity).await?;
            for f in &rows {
                println!(
                    "#{:<5} {:<9} {:<14} {}{}  {}",
                    f["id"],
                    f["severity"].as_str().unwrap_or("-"),
                    f["status"].as_str().unwrap_or(""),
                    f["host"].as_str().unwrap_or(""),
                    f["path"].as_str().unwrap_or(""),
                    f["title"].as_str().unwrap_or("")
                );
            }
            eprintln!("{} of {total} finding(s)", rows.len());
        }
        Offline::Project {
            action: ProjectAction::Export { project, out },
        } => {
            let svc = open(&data_path, &ProjectOpt { project: None }).await?;
            let id = match &project.project {
                Some(w) => Some(resolve_project(&svc.workspace, w).await?),
                None => None,
            };
            svc.export_project_bundle(id.as_deref(), &out).await?;
            println!("wrote {}", out.display());
        }
        Offline::Project {
            action: ProjectAction::Import { file, name },
        } => {
            let svc = open(&data_path, &ProjectOpt { project: None }).await?;
            let (id, name) = svc.import_project_bundle(&file, name.as_deref()).await?;
            println!("imported project {name:?} ({id})");
        }
    }
    Ok(())
}
