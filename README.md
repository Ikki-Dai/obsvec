# obsvec

[![Build](https://github.com/Ikki-Dai/obsvec/actions/workflows/build.yml/badge.svg)](https://github.com/Ikki-Dai/obsvec/actions/workflows/build.yml)

Obsidian 本地混合检索 CLI：**SQLite FTS5 + sqlite-vec** 存索引，**远程 bge-large-zh-v1.5** 做嵌入，**bge-reranker-v2-m3** 做重排。Rust 单二进制，无常驻进程、无本地模型常驻内存。

## 特性

- 索引默认落在当前目录 `./.index/obsvec.db`（单文件 + WAL）
- **增量索引**：文件 sha256 跳过未变文件；chunk 级 embedding 缓存，移动/未改内容不重复计费
- **标题感知切块**：按 `#`~`######` 分节，代码块不切断，保留真实行号
- **Frontmatter**：`title`、`tags`、`aliases`、`link`/`links`，并保留完整原始 YAML；正文内联 `#tag` 与 `[[wiki link]]` 一并入库
- **gitignore 语义排除**：内置默认 + `.obsvecignore` + `.obsvec.toml` + `--exclude`
- **混合检索**：FTS5 关键词 + 向量 KNN + 文件元数据加权 + RRF 融合 + 可选重排；向量/重排不可用时自动降级为纯 FTS
- 支持 `--json`；`--fts-only` / `--no-vector` 可在没有 API Key 时完整使用

## 构建

自行构建：

```bash
cargo build --release --locked
# 产物：target/release/obsvec（Windows 为 obsvec.exe）
```

或从 [Releases](https://github.com/Ikki-Dai/obsvec/releases) 下载预编译二进制：

| 平台 | 产物 |
|---|---|
| Windows x64 | `obsvec-windows-x64.zip` |
| Linux x64 | `obsvec-linux-x64.tar.gz` |

CI 由 [`.github/workflows/build.yml`](.github/workflows/build.yml) 驱动：推送 tag（`v*`）会跑测试并把两个平台的产物挂到 Release 上；普通 push 和 PR 也会跑测试与构建，产物作为 Actions artifact 保留 30 天。

## 快速开始

```bash
cd /path/to/your-vault

obsvec init                       # 创建 .index/、.obsvec.toml、.obsvecignore
export SILICONFLOW_API_KEY="<your-api-key>" # 嵌入与重排共用
obsvec index                      # 增量建索引（会调用远程 API）
obsvec search "sqlite-vec 内存占用"
obsvec tags
obsvec stats
```

没有 API Key 时：

```bash
obsvec index --fts-only
obsvec search --no-vector "内存占用"
```

之后拿到 Key，再执行一次 `obsvec index`，会自动补嵌缺失的向量。

## 命令

| 命令 | 说明 |
|---|---|
| `obsvec init [--force]` | 创建索引库、`.obsvec.toml`、`.obsvecignore`；`--force` 重建数据库 |
| `obsvec index` | 增量索引；`--full` 全量重建，`--fts-only` 只建全文索引，`--file <PATH>` 单文件/多文件增量，`--dry-run` 只扫描切块，`--exclude` 追加排除，`-v` 输出每文件进度 |
| `obsvec search <QUERY>` | 混合检索；`--top-k`、`--tag`（可重复，AND）、`--no-vector`、`--no-rerank`、`--json` |
| `obsvec tags [--limit N] [--json]` | 列出标签及笔记数 |
| `obsvec stats [--json]` | 文件/chunk/向量/标签/链接数、库大小、模型 |
| `obsvec config` | 打印最终生效配置 |

所有命令都支持 `--vault <DIR>`、`--db <PATH>`、`--config <PATH>`。默认 vault = 当前目录，DB = `<vault>/.index/obsvec.db`。

## 单文件增量（Agent hooks / 编辑器）

如果编辑器或 Agent hook 已经拿到具体文件名，用 `--file` 只处理这些文件，不扫描/比对其他文件内容，也不会删除其他索引：

```bash
obsvec index --file "002-业务知识/006-交易/016-app公募基金修改分红方式-业务实现.md"
obsvec index --file notes/a.md --file notes/b.md
obsvec index --file "notes/a.md"
obsvec index --file "/path/to/vault/notes/a.md"
```

行为：

- 路径可以是相对 vault 或绝对路径；大小写差异会尽量规范化
- 文件被忽略规则排除时跳过，不会强行入库
- **路径不存在**时删除该文件已有的索引记录（可用编辑器删除 hook 直接传旧路径）
- 重命名建议 hook 同时上报旧路径（删除）和新路径（新增）；只上报新路径时旧记录要等下次全量扫描才清理
- `--file` 仍会快速遍历一次 vault 来应用 `.gitignore`/`.obsvecignore` 规则，但不读取/哈希其他文件
- 数据库已设 `busy_timeout=5000`，多个 hook 并发触发时会串行等待写锁；建议 hook 端做 2–5 秒 debounce
- 不要用 `--file --full` 处理模型/切块参数变更；参数变更后应执行一次完整的 `obsvec index --full`

## 配置

`.obsvec.toml`（`obsvec init` 会生成模板）：

```toml
[vault]
path = "."

[index]
db = ".index/obsvec.db"
exclude = [".obsidian/", ".git/", ".trash/", ".index/", "node_modules/", "target/", "dist/", "build/", "*.excalidraw.md"]
ignore_file = ".obsvecignore"
max_chunk_tokens = 360
overlap_tokens = 50
index_inline_tags = true

[embedding]
kind = "openai"                    # openai | none（预留本地实现）
base_url = "https://api.siliconflow.cn/v1"
model = "BAAI/bge-large-zh-v1.5"
dim = 1024
api_key_env = "SILICONFLOW_API_KEY"
batch_size = 16
query_prefix = "为这个句子生成表示以用于检索相关文章："

[rerank]
kind = "siliconflow"               # siliconflow | none
base_url = "https://api.siliconflow.cn/v1"
model = "BAAI/bge-reranker-v2-m3"
api_key_env = "SILICONFLOW_API_KEY"
top_n = 30

[search]
top_k = 5
vector_top = 50
fts_top = 50
rrf_k = 60
meta_weight = 0.5
meta_top = 20
```

优先级：**CLI > 环境变量 > `.obsvec.toml` > 内置默认值**。

环境变量：

- `SILICONFLOW_API_KEY`（或通用回退 `OBSVEC_API_KEY`）
- `OBSVEC_VAULT`、`OBSVEC_DB`
- `OBSVEC_EMBEDDING_KIND`、`OBSVEC_EMBEDDING_BASE_URL`、`OBSVEC_EMBEDDING_MODEL`、`OBSVEC_EMBEDDING_DIM`
- `OBSVEC_RERANK_KIND`、`OBSVEC_RERANK_BASE_URL`、`OBSVEC_RERANK_MODEL`

API Key 只从环境变量读取，不写配置文件。

## 排除规则

三层叠加，均为 gitignore 语法：

1. 内置默认：`.obsidian/`、`.git/`、`.trash/`、`.index/`、`node_modules/`、`target/`、`dist/`、`build/`、`*.excalidraw.md`
2. `.obsvecignore`（默认文件名可配置）
3. `.obsvec.toml` 的 `[index].exclude` 与命令行 `--exclude`

同时会读取 vault 内的 `.gitignore`（不要求 vault 是 git 仓库）。

```gitignore
# .obsvecignore
附件/
日记/2024-*.md
*.pdf
```

## Frontmatter 与内联标签

```markdown
---
title: SQLite 向量检索
tags: [sqlite, rust, 数据库]
aliases: [向量库, sqlite-vec 笔记]
links: [其他笔记]
---

# 正文标题

正文里的 #内联标签 和 [[双链目标|别名]] 也会被索引。
```

- `tags` 支持数组或逗号/空白分隔的字符串
- `aliases`、`link`/`links` 支持字符串或数组
- `title` 缺失时取首个 H1，再退回文件名
- 代码块与行内代码里的 `#tag`、`[[link]]` 会被忽略
- 标签/别名/链接目标进入文件级 FTS，参与检索加权；`--tag` 做精确过滤

`max_chunk_tokens` 是**最终嵌入输入**的预算（含标题/标签/路径/标题路径和正文）。超出预算的代码块会被迫拆分；单批请求失败时客户端会二分重试，隔离并跳过个别超长输入。

## 工作原理

索引：

```
遍历 .md（ignore 规则）
  → 解析 frontmatter / 内联标签 / wiki link
  → 按标题分节切块（代码块保护、行号、重叠）
  → 文件 hash 比对 + chunk 级 embedding 缓存
  → SQLite: files / file_tags / fts_files / chunks / fts_chunks / vec_chunks
```

检索：

```
query
 ├─ fts_chunks top-50（jieba 分词 + bm25）
 ├─ fts_files  top-20（title/aliases/tags/links）
 └─ query 前缀 embedding → vec_chunks KNN top-50
        ↓
   RRF(k=60) + 元数据加权
        ↓
   --tag 过滤 → top-30 重排 → top-k
```

向量或重排请求失败时自动降级为纯 FTS，并在 stderr 提示。

## 变更模型 / 切块参数

索引库会记录 embedding kind、model、dim 与 chunker 指纹。以下情况普通 `index` 会报错并提示：

- 换 embedding 模型 / 维度 / provider
- 修改 `max_chunk_tokens`、`overlap_tokens`、`index_inline_tags`

按提示执行 `obsvec index --full` 即可重建；未变化的文件与 chunk 仍会先查缓存，但模型/切块参数变化会使对应缓存失效。

## 验证

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

测试覆盖：frontmatter（数组/字符串/畸形 YAML/BOM/`...` 结束符）、内联标签与链接、代码块保护、切块与行号/重叠/预算上限、ignore 规则、配置解析与优先级（CLI > 环境变量 > 配置文件）、SQLite + vec0 读写、向量检索与重排、CLI 端到端（索引/检索/标签过滤/别名/增量/删除/`.obsvecignore`/`--exclude`/dry-run/`init`/`tags`/`config`/错误路径）。

## 注意

- `.index/` 已在默认排除中；建议同时加入 `.gitignore`，不要把索引提交或放进 Obsidian Sync / iCloud 同步目录（WAL + 同步可能损坏库）。
- 远程嵌入/重排会把笔记内容发送到你配置的服务；敏感 vault 请改用本地模型或自建服务。
- 本版非目标：MCP/HTTP 服务、文件监听、Obsidian 插件、本地 ONNX/GGUF 实现（仅保留 `Embedder`/`Reranker` trait）、PDF/图片/Canvas、反向链接查询。
