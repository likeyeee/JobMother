//! Console client. Windows builds can run one existing account in an invisible WebView2 window.

use clap::{Parser, Subcommand};
use kura_engine::KuraService;
use kura_storage::export::RowFilter;
use kura_storage::lock::is_active;
use kura_types::{dump_config, load_config, readable_salary, Config, RunMode};
#[cfg(all(windows, feature = "webview"))]
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser, Debug)]
#[command(
    name = "kura-cli",
    version,
    about = "JobMother 命令行：后台预览、投递、状态查询、导出与诊断。"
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
        /// 桌面端账号 ID，从 KURA_DATA_DIR 或程序同级的 data 读取
        #[arg(long, conflicts_with = "config")]
        account: Option<String>,
        #[arg(short, long, default_value = "config.yaml")]
        config: PathBuf,
        #[arg(long)]
        max_jobs: Option<u64>,
    },
    /// 运行任务；不传 --send 时等同于 preview
    Run {
        /// 桌面端账号 ID，使用该账号的有效策略和独立会话
        #[arg(long, conflicts_with = "config")]
        account: Option<String>,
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
    /// 用已保存的桌面会话检查网站登录状态，不搜索或发送
    CheckLogin {
        #[arg(long)]
        account: String,
    },
    /// 只读核对一条未决投递，不发起沟通或发送
    Verify {
        #[arg(long)]
        account: String,
        #[arg(long)]
        job_id: String,
    },
    /// 检查本账号已投职位的新消息，带 --send 时只对本次尚未回复的消息自动回复
    CheckReply {
        #[arg(long)]
        account: String,
        #[arg(long)]
        job_id: String,
        #[arg(long)]
        send: bool,
        #[arg(long, requires = "send")]
        yes: bool,
        /// 本次已投会话的回复单独记账，不受投递每日上限影响
        #[arg(long, requires = "send")]
        independent_quota: bool,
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

#[cfg(all(windows, feature = "webview"))]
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

/// Resolve an explicit desktop account. Never guess an account from a platform name.
fn desktop_target(account: Option<String>, config: &Path) -> Result<(PathBuf, String), String> {
    if let Some(id) = account {
        let id = kura_types::validate_account_id(&id).map_err(|e| e.to_string())?;
        return Ok((kura_types::data_dir(), id));
    }
    if config.file_name().and_then(|s| s.to_str()) == Some("config.yaml") {
        if let Some(folder) = config.parent() {
            let accounts = folder.parent().unwrap_or(Path::new(""));
            if accounts.ends_with("accounts") {
                if let Some(id) = folder.file_name().and_then(|s| s.to_str()) {
                    let id = kura_types::validate_account_id(id).map_err(|e| e.to_string())?;
                    return Ok((accounts.parent().unwrap_or(Path::new(".")).to_owned(), id));
                }
            }
        }
    }
    Err("请用 --account 指定已登录的桌面账号 ID，或用 -c 指向 data/accounts/<账号ID>/config.yaml。独立配置文件没有浏览器会话。".into())
}

fn run_desktop(
    target: (PathBuf, String),
    mode: RunMode,
    yes: bool,
    max_jobs: Option<u64>,
    max_sends: Option<u32>,
) -> Result<ExitCode, String> {
    #[cfg(all(windows, feature = "webview"))]
    {
        let (root, id) = target;
        let root = std::path::absolute(root).map_err(|_| "数据目录路径无效".to_string())?;
        println!("账号 {id}，模式 {mode}");
        kura_desktop_lib::with_background_account(root, id, move |svc| async move {
            let mut cfg = svc.config();
            if let Some(limit) = max_sends {
                cfg.run.max_sends = cfg.run.max_sends.min(limit);
            }
            if let Some(limit) = max_jobs {
                cfg.search.max_jobs = Some(cfg.search.max_jobs.unwrap_or(limit).min(limit));
            }
            cfg.validate().map_err(|e| e.to_string())?;
            if mode == RunMode::Send {
                kura_types::validate_platform(&cfg).map_err(|e| format!("配置错误：{e}"))?;
                if !confirm_send(&cfg, yes)? {
                    println!("已取消。");
                    return Ok(ExitCode::SUCCESS);
                }
            }
            let run = svc.run_foreground(mode, max_jobs, max_sends).await
                .map_err(|err| err.clean_message())?;
            println!(
                "任务 {}，状态 {}，浏览 {}，匹配 {}，尝试 {}，确认送达 {}，跳过 {}，错误 {}。",
                run.run_id, run.status, run.scanned, run.matched, run.attempts,
                run.sent, run.skipped, run.errors
            );
            if !run.note.is_empty() {
                println!("{}", kura_types::error::clean_error_text(&run.note));
            }
            Ok(if run.status == "completed" { ExitCode::SUCCESS } else { ExitCode::from(1) })
        })
    }
    #[cfg(not(all(windows, feature = "webview")))]
    {
        let _ = (target, mode, yes, max_jobs, max_sends);
        Err("当前构建未启用 Windows WebView2，请使用 Windows 默认构建。".into())
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match execute(cli) {
        Ok(code) => code,
        Err(msg) => {
            eprintln!("{msg}");
            ExitCode::from(2)
        }
    }
}

fn execute(cli: Cli) -> Result<ExitCode, String> {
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
                "# 后台预览与投递请使用已登录的桌面账号，如 kura-cli preview --account <账号ID>。\n{}",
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
        Commands::Verify { account, job_id } => {
            #[cfg(all(windows, feature = "webview"))]
            {
                let (root, id) = desktop_target(Some(account), Path::new(""))?;
                kura_desktop_lib::with_background_account(root, id, move |svc| async move {
                    let started = svc
                        .start_task(serde_json::json!({"mode":"verify","jobId":job_id}))
                        .await
                        .map_err(|e| e.clean_message())?;
                    let rid = started["runId"].as_str().ok_or("无法取得核验任务编号")?;
                    while svc.is_busy() {
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    }
                    let run = svc
                        .store()
                        .run(rid)
                        .map_err(|e| e.clean_message())?
                        .ok_or("未找到核验结果")?;
                    println!("只读核验 {}，状态 {}。{}", rid, run.status, run.note);
                    Ok(if run.status == "completed" {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::from(1)
                    })
                })
            }
            #[cfg(not(all(windows, feature = "webview")))]
            {
                let _ = (account, job_id);
                Err("核验功能需要 Windows WebView2".into())
            }
        }
        Commands::CheckReply {
            account,
            job_id,
            send,
            yes,
            independent_quota,
        } => {
            #[cfg(all(windows, feature = "webview"))]
            {
                let (root, id) = desktop_target(Some(account), Path::new(""))?;
                if send && !yes {
                    print!("将由 AI 回复账号 {id} 下职位 {job_id} 的待回复消息，确认发送？[y/N] ");
                    io::stdout().flush().map_err(|e| e.to_string())?;
                    let mut line = String::new();
                    io::stdin()
                        .read_line(&mut line)
                        .map_err(|e| e.to_string())?;
                    if !matches!(line.trim().to_lowercase().as_str(), "y" | "yes") {
                        return Ok(ExitCode::SUCCESS);
                    }
                }
                kura_desktop_lib::with_background_account(root, id, move |svc| async move {
                    let v = svc
                        .check_job_reply(&job_id, send, independent_quota)
                        .await
                        .map_err(|e| e.clean_message())?;
                    println!("{}", v);
                    Ok(if v["status"] == "completed" {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::from(1)
                    })
                })
            }
            #[cfg(not(all(windows, feature = "webview")))]
            {
                let _ = (account, job_id, send, yes, independent_quota);
                Err("消息检查需要 Windows WebView2".into())
            }
        }
        Commands::CheckLogin { account } => run_desktop(
            desktop_target(Some(account), Path::new(""))?, RunMode::Login, false, None, None,
        ),
        Commands::Preview { account, config, max_jobs } => run_desktop(
            desktop_target(account, &config)?, RunMode::Preview, false, max_jobs, None,
        ),
        Commands::Run { account, config, send, yes, max_jobs, max_sends } => {
            if yes && !send {
                return Err("--yes 需与 --send 一起使用".into());
            }
            let mode = if send { RunMode::Send } else { RunMode::Preview };
            run_desktop(desktop_target(account, &config)?, mode, yes, max_jobs, max_sends)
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
