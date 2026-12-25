# JobMother

面向国内主流招聘网站的多平台、多账号本地求职工作台（基于 Rust + Tauri v2）。

## 这是什么

JobMother 帮助求职者在一个桌面应用里统一管理多个招聘平台账号，自动化完成职位筛选、打招呼投递与消息回复跟进：

- **支持 6 大招聘平台**：BOSS 直聘、智联招聘、猎聘、前程无忧（51job）、58同城、鱼泡网。
- **多账号并行与隔离**：每个账号拥有独立的内置浏览器登录态、投递规则与本地历史记录，支持多账号后台并发运行与实时网页视口预览。
- **简历解析与精准筛选**：本地解析 PDF / DOCX / TXT 简历，按关键词、城市、薪资区间、排除公司与岗位规则筛选职位，自动防重复投递。
- **自定义与 AI 沟通**：支持模板招呼语、AI 生成个性化招呼及消息自动回复，可接入 DeepSeek、OpenAI、Ollama 等任意 OpenAI 兼容模型（自带 Key，无云端账号依赖）。
- **便携本地运行**：配置、简历、浏览器会话与投递历史全部保存在程序同级 `./data` 目录（可通过 `KURA_DATA_DIR` 自定义）。

## 怎么使用

### 1. 下载运行（Windows）

前往 [Releases 页面](https://github.com/likeyeee/JobMother/releases/latest) 直接下载最新版 [jobmother.exe](https://github.com/likeyeee/JobMother/releases/latest/download/jobmother.exe)，放到任意文件夹双击即可运行（需要 Windows 10/11，依赖系统内置 WebView2 运行时）。

### 2. 桌面端上手步骤

1. **添加账号并登录**
   - 在「账号矩阵」点击 **添加账号**，选择招聘平台后打开预览视口扫码登录。
   - 也支持按住顶部拾取图标直接拖到已登录招聘网站的 Chrome / Edge 窗口自动导入登录态，或粘贴 Cookie / cURL 导入。
2. **上传简历与配置策略**
   - 进入「全局策略」，点击或拖入本地简历文件（PDF / DOCX / TXT）。
   - 设置搜索关键词、城市、平台筛选条件、薪资与排除规则、招呼语模板及投递间隔节奏。
   - 若某个账号需要差异化设置，可在其账号卡片上点击配置按钮进行独立覆写。
3. **配置 AI 模型（可选）**
   - 进入「设置」填写模型服务地址、模型名与 API Key（支持 DeepSeek、OpenAI、本地 Ollama 等），或参考 `.env.example` 创建 `.env` 配置环境变量。
   - 配置完成后可用于简历要点提取、智能匹配与自动回复生成。
4. **启动任务与查看记录**
   - 点击单个账号卡片上的启动按钮，或勾选多个账号批量启动后台投递。
   - 在「投递记录」「消息回复」「运行日志」中查看实时进展、回复招聘者消息，或导出 CSV 记录与诊断文件。

### 3. 从源码编译与命令行使用（可选）

如需自行编译（需 Rust 工具链）或使用无界面命令行版 `kura-cli.exe`：

```powershell
# 编译桌面端与命令行端
cargo build --release -p kura-desktop -p kura-cli

# 命令行：生成配置 / 预览匹配职位 / 执行投递
.\target\release\kura-cli.exe init -c config.yaml
.\target\release\kura-cli.exe preview -c config.yaml
.\target\release\kura-cli.exe run -c config.yaml --send
```

## 开源协议

本项目采用 [MIT](LICENSE-MIT) / [Apache-2.0](LICENSE-APACHE) 双许可协议。
