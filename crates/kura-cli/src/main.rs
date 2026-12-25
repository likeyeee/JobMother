//! Lightweight, zero-GUI `kura-cli` binary backed directly by `KuraService`.

use clap::{Parser, Subcommand};
use kura_engine::KuraService;
use kura_storage::export::RowFilter;
use kura_storage::lock::is_active;
use kura_types::{dump_config, load_config, readable_salary, Config, RunMode};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser, Debug)]
#[command(
    name = "kura-cli",
    version,
    about = "OpenKura CLI：搜索、预览、投递、状态查询、历史导出与诊断（零 GUI 依赖）。"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// 生成默认配置文件（已有配置不覆盖）
    Init {
        #[arg(short, long, default_value = "config.yaml")]
        config: PathBuf,
    },
    /// 校验并输出当前完整配置
    Config {
        #[arg(short, long, default_value = "config.yaml")]
        config: PathBuf,
    },
    /// 搜索并预览匹配职位（不点击投递或沟通）
    Preview {
        #[arg(short, long, default_value = "config.yaml")]
        config: PathBuf,
        #[arg(long)]
        max_jobs: Option<u64>,
    },
    /// 运行任务；不传 --send 时等同于 preview
    Run {
        #[arg(short, long, default_value = "config.yaml")]
        config: PathBuf,
        #[arg(long)]
        send: bool,
        #[arg(short, long)]
        yes: bool,
        #[arg(long)]
        max_jobs: Option<u64>,
        #[arg(long)]
        max_sends: Option<u32>,
    },
    /// 查看最近一次任务状态
    Status {
        #[arg(short, long, default_value = "config.yaml")]
        config: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// 查询或导出投递历史（支持 .csv BOM + 防公式注入 / .json）
    History {
        #[arg(short, long, default_value = "config.yaml")]
        config: PathBuf,
        #[arg(long)]
        status: Option<String>,
        #[arg(long, default_value_t = 100)]
        limit: usize,
        #[arg(long)]
        export: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// 导出最近任务或指定 run_id 的只读脱敏诊断报告
    Diagnose {
        #[arg(short, long, default_value = "config.yaml")]
        config: PathBuf,
        #[arg(long)]
        run_id: Option<String>,
        #[arg(long)]
        export: Option<PathBuf>,
    },
}

fn open_service(config_path: &Path) -> Result<KuraService, String> {
    let cfg = if config_path.exists() {
        load_config(config_path, false).map_err(|e| format!("配置错误：{e}"))?
    } else {
        Config::default()
    };
    let dir = cfg.directory(config_path);
    KuraService::open_headless(dir, config_path).map_err(|e| format!("服务初始化失败：{e}"))
}

fn confirm_send(cfg: &Config, yes: bool) -> Result<bool, String> {
    println!(
        "发送范围：{}；{}；平台：{}；本次最多 {} 次。",
        cfg.search.keywords.join(", "),
        cfg.search.city,
        cfg.platform.display_name(),
        cfg.run.max_sends
    );
    if yes {
        return Ok(true);
    }
    print!("按以上配置开始真实发送？[y/N] ");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer).map_err(|e| e.to_string())?;
    Ok(matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match execute(cli).await {
        Ok(code) => code,
        Err(msg) => {
            eprintln!("{msg}");
            ExitCode::from(2)
        }
    }
}

async fn execute(cli: Cli) -> Result<ExitCode, String> {
    match cli.command {
        Commands::Init { config } => {
            if config.exists() {
                return Err(format!("配置已存在：{}", config.display()));
            }
            if let Some(parent) = config.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
            }
            let content = format!(
                "# 先运行桌面端或配置浏览器驱动完成登录，再运行 kura-cli preview。\n{}",
                dump_config(&Config::default()).map_err(|e| e.to_string())?
            );
            std::fs::write(&config, content).map_err(|e| e.to_string())?;
            println!("已创建 {}", config.display());
            Ok(ExitCode::SUCCESS)
        }
        Commands::Config { config } => {
            let cfg = load_config(&config, false).map_err(|e| format!("配置错误：{e}"))?;
            print!("{}", dump_config(&cfg).map_err(|e| e.to_string())?);
            Ok(ExitCode::SUCCESS)
        }
        Commands::Preview { config, max_jobs } => {
            let svc = open_service(&config)?;
            match svc.run_foreground(RunMode::Preview, max_jobs, None).await {
                Ok(run) => {
                    println!(
                        "状态：{}；浏览 {}，匹配 {}，已发送 {}，跳过 {}。",
                        run.status, run.scanned, run.matched, run.sent, run.skipped
                    );
                    Ok(ExitCode::SUCCESS)
                }
                Err(err) => {
                    eprintln!("预览需要浏览器驱动与平台适配器挂载：{err}");
                    Ok(ExitCode::from(1))
                }
            }
        }
        Commands::Run {
            config,
            send,
            yes,
            max_jobs,
            max_sends,
        } => {
            if yes && !send {
                return Err("--yes 需与 --send 一起使用".into());
            }
            let svc = open_service(&config)?;
            if send {
                let mut cfg = svc.config();
                if let Some(ms) = max_sends {
                    cfg.run.max_sends = ms;
                }
                kura_types::validate_platform(&cfg).map_err(|e| format!("配置错误：{e}"))?;
                if !confirm_send(&cfg, yes)? {
                    println!("已取消。");
                    return Ok(ExitCode::SUCCESS);
                }
            }
            let mode = if send { RunMode::Send } else { RunMode::Preview };
            match svc.run_foreground(mode, max_jobs, max_sends).await {
                Ok(run) => {
                    println!(
                        "状态：{}；浏览 {}，匹配 {}，已发送 {}，跳过 {}。",
                        run.status, run.scanned, run.matched, run.sent, run.skipped
                    );
                    if matches!(run.status.as_str(), "failed" | "needs_attention") {
                        Ok(ExitCode::from(1))
                    } else {
                        Ok(ExitCode::SUCCESS)
                    }
                }
                Err(err) => {
                    eprintln!("执行需要浏览器驱动与平台适配器挂载：{err}");
                    Ok(ExitCode::from(1))
                }
            }
        }
        Commands::Status { config, json } => {
            let svc = open_service(&config)?;
            let store = svc.store();
            let active = is_active(svc.data_dir());
            let run = store.latest_run().map_err(|e| e.to_string())?;
            let attempts_today = store.attempts_today().map_err(|e| e.to_string())?;
            if json {
                let payload = serde_json::json!({
                    "dataDir": svc.data_dir().to_string_lossy(),
                    "active": active,
                    "attemptsToday": attempts_today,
                    "run": run,
                });
                println!("{}", serde_json::to_string_pretty(&payload).unwrap());
                return Ok(ExitCode::SUCCESS);
            }
            match run {
                None => println!("状态：尚无任务；今日尝试：{attempts_today}"),
                Some(r) => {
                    println!("任务：{}（{}）", r.run_id, r.mode);
                    println!(
                        "状态：{}{}",
                        r.status,
                        if active { " [运行中]" } else { "" }
                    );
                    println!(
                        "浏览 / 匹配 / 发送：{} / {} / {}",
                        r.scanned, r.matched, r.sent
                    );
                    println!("跳过 / 错误：{} / {}", r.skipped, r.errors);
                    println!("今日发送尝试：{attempts_today}");
                    println!("更新时间：{}", r.updated_at);
                    if !r.note.is_empty() {
                        println!("备注：{}", r.note);
                    }
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::History {
            config,
            status,
            limit,
            export,
            json,
        } => {
            let svc = open_service(&config)?;
            if let Some(out_path) = export {
                let filter = RowFilter {
                    status,
                    ..Default::default()
                };
                let count = svc
                    .export_history_csv(&out_path, Some(filter))
                    .map_err(|e| e.to_string())?;
                println!("已导出 {count} 条：{}", out_path.display());
                return Ok(ExitCode::SUCCESS);
            }
            let rows = svc
                .store()
                .history(status.as_deref(), limit)
                .map_err(|e| e.to_string())?;
            if json {
                println!("{}", serde_json::to_string_pretty(&rows).unwrap());
            } else {
                for row in &rows {
                    println!(
                        "{} | {} · {} | {} | {} | {}",
                        row.job_id,
                        row.company,
                        row.title,
                        row.location,
                        readable_salary(&row.salary),
                        row.status
                    );
                }
                println!("共 {} 条。", rows.len());
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Diagnose {
            config,
            run_id,
            export,
        } => {
            let svc = open_service(&config)?;
            let target_run = match run_id {
                Some(id) => Some(id),
                None => svc
                    .store()
                    .latest_run()
                    .map_err(|e| e.to_string())?
                    .map(|r| r.run_id),
            };
            if let Some(id) = target_run {
                if let Some(out) = export {
                    svc.export_diagnostics_json(&id, &out)
                        .map_err(|e| e.to_string())?;
                    println!("已导出诊断报告：{}", out.display());
                } else {
                    let diag = svc
                        .store()
                        .diagnostics_detail(&id)
                        .map_err(|e| e.to_string())?;
                    println!("{}", serde_json::to_string_pretty(&diag).unwrap());
                }
                Ok(ExitCode::SUCCESS)
            } else {
                println!("尚无任务记录可供诊断。");
                Ok(ExitCode::SUCCESS)
            }
        }
    }
}
