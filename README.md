# jk

一个用 Rust 写的极简 ranger 风格终端文件浏览器：三列布局、一个光标，退出时把选中的路径交给 shell。

```
┌~────────────────────┐┌~/projects───────────┐┌project/────────────────────────────────────┐
│projects/            ││notes/               ││scripts/                                    │
│.bashrc           72B││project/             ││src/                                        │
│                     ││                     ││Cargo.toml                               27B│
│                     ││                     ││                                            │
│                     ││                     ││                                            │
└─────────────────────┘└2 items──────────────┘└3 entries───────────────────────────────────┘
j/k move  h/l up/down  Enter open  . hidden  O bookmark  o bookmarks  :… project · dir · now
```

左列是父目录（当前目录那一行高亮），中列是当前目录（光标所在行高亮），右列是预览：
光标在目录上显示它下一层的内容，在文本文件上显示文件内容，其它情况留空。
进入文件系统根目录 `/` 时没有上层可显示，左列会自动隐藏、宽度让给中列。

## 特性

- **三列浏览 + 预览**：文本预览带行号（最多 500 行 / 256 KiB），目录预览显示下一层。
- **纯键盘**：`j k h l` 浏览，`g G`、`PgUp/PgDn`、`Ctrl-d/u` 快速移动。
- **`:` 路径跳转**：输入路径直接跳过去，`Tab` 补全、候选循环、`~` 展开。
- **标签**：`O` 保存当前目录，`o` 打开列表跳转；列表首行是当前目录，再按一次 `o` 就退出到该目录。
- **按后缀打开**：`[openers]` 里配好 `pdf = "/usr/bin/zathura"`，回车交给对应程序。
- **退出即可 cd**：写 cwd 文件 + shell 包装函数，首次运行自动安装；也可 `--cwd-file` 手动指定。
- **二次确认退出**：`q` / `Esc` / `Ctrl-C` 要连按两次（3 秒内、同一个键）。
- **配置文件** `~/.config/jk.toml`，`jk config` 一键生成并编辑；配置有问题会自动回退并在状态栏提示。
- **中文友好**：全程按 Unicode 显示宽度排版，中文文件名/内容不会把边框顶歪。

## 安装

只在 Linux x86_64 上验证过。jk **运行时不依赖 Rust**，只依赖系统 libc。

### 有 Rust 的机器

需要 Rust 1.85+（edition 2024）。

```sh
cargo build --release
sudo ./target/release/jk install     # 复制到 /usr/local/bin/jk
eval "$(jk shell-init)"              # 让当前 shell 支持「退出即 cd」
```

注意：这样构建出来的是动态链接 glibc 的版本，跨发行版拷给别人可能报
`version 'GLIBC_x.xx' not found`。要分发请用下面的静态版。

### 没有 Rust 的机器

```sh
# 1) 在任意一台有 Rust 的机器上构建静态二进制：dist/jk，约 1.7 MB，无动态依赖
./scripts/build-static.sh

# 2) 把整个目录拷到目标机器，然后
./install.sh                 # 装到 /usr/local/bin
./install.sh ~/.local/bin    # 也可以装到别处
eval "$(jk shell-init)"      # 让当前 shell 支持「退出即 cd」
```

`install.sh` 优先用 `dist/jk`（静态，任何 x86_64 Linux 都能跑），没有时才回退到 `cargo build --release`。
`dist/` 已加入 `.gitignore`，二进制不进仓库，发布时单独附带。

| 命令 | 作用 |
| --- | --- |
| `install.sh [DIR]` | 免 Rust 安装脚本：优先静态二进制，否则 cargo 构建 |
| `scripts/build-static.sh` | 构建 `dist/jk` 静态二进制（musl，零动态依赖） |
| `jk install [DIR]` | 复制**当前运行的**二进制到 `DIR`（默认 `/usr/local/bin`），已存在则覆盖 |
| `jk uninstall` | 删除 `$PATH` 里找到的 jk（先跑 `--version` 确认是它），并清理 shell 包装 |
| `jk --sh-install`（`jk shell-install`） | 把包装函数写进 `~/.bashrc`，带备份、幂等 |
| `jk --sh-clean`（`jk shell-clean`） | 删掉 `~/.bashrc` 里的包装配置，带备份 |
| `cargo install --path .` | 装了 Rust 的话，也可以直接装到 `~/.cargo/bin` |

`jk install` 和 `install.sh` 都不会改 `PATH`：目标目录不在 `$PATH` 时会打印需要追加的那一行，由你自己粘进 shell 配置。
装到 `/usr/local/bin` 一般不需要额外操作；没有写权限时会提示用 `sudo`。

## 用法

```sh
jk                      # 浏览当前目录
jk ~/Documents          # 从指定目录开始
jk src/main.rs          # 传文件：直接回显绝对路径，不进界面
jk config               # 打开（必要时创建）~/.config/jk.toml
jk --help               # 全部参数
```

退出时往 stdout 写什么：

| 场景 | stdout | 退出码 |
| --- | --- | --- |
| 选中目录（回车 / `o` `o`） | 目录绝对路径 | 0 |
| 选中非文本文件 | 文件绝对路径 | 0 |
| 文本文件 / 命中 `[openers]` | 无 | 编辑器或工具自己的退出码 |
| `q` 退出 | 无 | 0 |

文本文件和 `[openers]` 命中项是通过 `exec` 把 jk 进程**原地替换**成目标程序的：编辑器一启动，jk 就不存在了，
`ps` 里只剩 `nvim` / `zathura`，不会留后台进程，shell 的作业控制也保持正常。

## 键位

| 键 | 作用 |
| --- | --- |
| `j` / `k` | 光标下移 / 上移 |
| `h` | 去上层目录，光标停回刚才那个目录上 |
| `l` | 进入光标所在的目录（记住上次在该目录里的位置） |
| `g` / `G` | 跳到第一项 / 最后一项 |
| `PageDown` / `PageUp` | 整页移动 |
| `Ctrl-d` / `Ctrl-u` | 半页移动 |
| `.` | 切换隐藏文件，只影响当前这次运行，不写配置 |
| `:` | 输入路径跳转（`Tab` 补全，`Enter` 跳转） |
| `O` | 把当前目录存成标签，写入配置文件 |
| `o` | 列出标签并跳转；列表首行是当前目录，再按一次 `o` 退出到该目录 |
| `Enter` | 目录 / 非文本文件：输出路径并退出；文本文件或 `[openers]` 命中项：替换成目标程序 |
| `q` / `Esc` / `Ctrl-C` | 退出，同一个键连按两次（3 秒内）才生效 |

第一次按退出键只会在状态栏提示 `press q again to quit`；3 秒内再按同一个键才退出，按别的键就作废。

### `:` 输入行

- `Enter`：目标是目录就进去；是文件就跳到它所在的目录并选中它；
- 相对路径按当前目录解析，`~` 展开为 `$HOME`；
- `Tab`：唯一匹配直接补全（目录自动补 `/`），多个匹配先补公共前缀，再按 `Tab` 在候选间循环，右侧显示 `N matches`；
- 路径不存在时右侧显示 `no such path: ...`，输入行保持打开可修改；
- `Esc` / `Ctrl-C` 取消，`Ctrl-U` 清空，`Backspace` 删字符。

### 标签列表

第一行固定是 `./  <当前目录>`。

| 键 | 作用 |
| --- | --- |
| `j` / `k` / `g` / `G` | 选择 |
| `Enter` | 跳到选中的标签（选中第一行只提示 `already in ...`） |
| `o` | 退出 jk，把**当前目录**交给 shell（不管光标在哪一行） |
| `d` 然后大写 `D` | 删除选中的标签；按其它键取消；第一行不能删 |
| `Esc` / `q` | 关闭列表 |

所以 `o` `o` 连按就是「留在这里并退出」。

## 配置文件

路径固定为 `~/.config/jk.toml`（只看 `$HOME`，不读 `$XDG_CONFIG_HOME`），用 `jk config` 可以生成并编辑。
文件不存在就用默认值；文件有问题（语法错误、字段拼错、数值非法）时，坏掉的部分退回默认并在状态栏提示，
程序照常启动。

```toml
# 编辑器：只写可执行文件路径，不带参数；不写则依次尝试 $VISUAL / $EDITOR / nvim / vim / vi / nano
editor = "/usr/bin/nvim"

# 右列是否预览文本文件内容；关掉后文本文件仍然可以回车编辑
text_preview = true

# 启动时是否显示点文件；运行中按 `.` 只切换当前实例，不改这里
show_hidden = true

# 退出时是否把选中的目录写进 cwd 文件（并在首次启动时自动安装 shell 包装）
write_cwd_file = true

# 标签：按 O 写入，也可以手写
bookmarks = ["/etc", "~/Documents"]

# 三列宽度，单位百分比，三者之和必须正好是 100
[columns]
left = 25
middle = 25
right = 50

# 按后缀名指定打开工具（回车时 jk 会被替换成该程序）
[openers]
pdf = "/usr/bin/zathura"
png = "/usr/bin/feh"
md  = "/usr/bin/glow"
```

规则：

- **列宽之和必须是 100**，否则提示 `columns must add up to 100 but add up to 30, using 25/25/50` 并退回默认值；
- 只写部分字段没问题，没写的用默认值；
- 字段名写错会被当成未知字段报出来，不会静默忽略；
- `editor` 和 `openers` 的值都当作**一个可执行文件路径**，不做分词，所以路径里带空格也能用；
- `[openers]` 的键是后缀名，大小写和前面的点会被规范化（`pdf` 与 `.PDF` 相同），并且优先于编辑器；
- 标签由 `O` 写入、`d`+`D` 删除；写回时其它字段保留，但**注释和排版会丢失**；配置文件本身语法错误时拒绝覆盖。

## 退出时自动 cd

jk 是普通子进程，**改不了启动它的那个 shell 的目录**——这是 Unix 的规则，不是 jk 的缺陷。
jk 的做法和 ranger / yazi 一样：把退出时的目录写进一个文件，由 shell 侧的包装函数读出来再 `cd`。

**cwd 文件的来源**（优先级从高到低）：

| 来源 | 何时写 | 说明 |
| --- | --- | --- |
| `--cwd-file=PATH` | 显式指定，永远生效 | 即使配置里关了也会写 |
| 环境变量 `JK_CWD_FILE` | `write_cwd_file = true` 时 | 包装函数用它传每次运行的随机文件 |
| `~/.cache/jk/cwd-<pid>-<纳秒>` | `write_cwd_file = true` 时 | jk 自己生成随机名，多实例互不覆盖 |

内容是退出目录的原始路径字节、没有结尾换行；**只有在「选中目录」退出时才写**（回车选目录、`o` `o`），
选文件或 `q` 退出都不写。启动时会顺手清理 `~/.cache/jk/` 里超过 24 小时的旧文件。

**安装包装（推荐）**

`write_cwd_file = true` 时，jk 首次启动会自动把包装写进 `~/.bashrc` 并提示：

```
jk: installed the shell wrapper in ~/.bashrc (backup: ~/.bashrc.jk-bak-1797092487)
    enable it in this shell right now: eval "$(jk shell-init)"
    or open a new shell, or run: source ~/.bashrc
```

当前 shell 里执行一次下面这行就立即生效（不用重开终端）：

```sh
eval "$(jk shell-init)"
```

之后：选中目录或 `o` `o` 退出 → shell `cd` 过去；选文件 → 只回显路径；`q` 退出 → shell 保持原地。

包装函数用 `$XDG_CACHE_HOME/jk/cwd.$$.$RANDOM` 为每次运行生成独立文件，读完即删，多开互不影响；
`install` / `uninstall` / `config` / `shell-init` / `--sh-install` / `--sh-clean` 等子命令会被原样透传。
也可以用 `jk --sh-install` 手动安装，或自己往 `~/.bashrc` 加 `eval "$(jk shell-init)"`。

**关闭与清理**

把 `write_cwd_file` 设为 `false` 可彻底关闭（只有显式 `--cwd-file` 仍会写），再用 `jk --sh-clean` 清掉 bashrc 里的配置：

```console
$ jk --sh-clean
removed 2 jk line(s) from ~/.bashrc (backup: ~/.bashrc.jk-bak-1797091911)
```

它会识别标记块 `# >>> jk shell-init >>>` … `# <<< jk shell-init <<<` 和裸的 `eval "$(jk shell-init)"` 行，
删除前先备份；没找到就打印 `nothing to clean`。注意：只要 `write_cwd_file` 还是 `true`，下次启动会把包装装回来。

**不用包装器的用法**

```sh
cd "$(jk)"                # 选目录：退出后进入该目录
f=$(jk); echo "$f"        # 选非文本文件：拿到路径
```

界面画在 `/dev/tty` 上、stdout 只留那一行路径，所以 `$( )` 捕获到的内容不会混入终端转义序列
（没有控制终端时自动退回 stdout）。

## 行为细节

- **排序**：目录在前，文件在后，各自按名称忽略大小写排序。
- **标记**：`/` 目录，`@` 符号链接，`*` 可执行文件，`!` 断链。
- **特殊文件**：FIFO、socket、设备节点一律按二进制处理，且永远不会被打开（打开 FIFO 会永久阻塞）。
- **文本判定**：先看扩展名/文件名白名单，未命中再嗅探前 8KB（含 NUL 判为二进制，否则要求合法 UTF-8）。
  判定与 `text_preview` 无关，关掉预览也能回车编辑。
- **预览上限**：文本 500 行 / 256 KiB，目录 200 条；标题栏显示真实总数和是否截断。
- **宽度处理**：全程按 Unicode 显示宽度计算，控制字符替换为空格，Tab 展开为 4 格。
- **打开优先级**：`[openers]` 命中 → 配置里的 `editor` → `$VISUAL` / `$EDITOR` → 什么也不做（直接交路径）。
  前两者用 `exec` 替换进程，程序启动不了时才退化为「打印错误 + 交出路径」。
- **终端状态**：无论正常退出还是 panic，都会恢复 raw mode、退出备用屏幕并重新显示光标。
- **退出码**：0 为正常；参数错误、路径不存在、`uninstall` 遇到同名但非 jk 的文件时为 1。

## 常见问题

**首次运行 `jk` 后 shell 没有 cd？**
自动安装的包装只对之后启动的 shell 生效。在当前 shell 执行一次 `eval "$(jk shell-init)"` 即可，不用重开终端。

**`jk` 报 `No such file or directory`，但 `which jk` 有路径？**
shell（bash/zsh）缓存了旧的命令路径。执行 `hash -r` 清掉缓存即可，`jk install` / `uninstall` 也会打印这条提示。

**配置文件写坏了会怎样？**
不会导致启动失败：坏掉的部分退回默认值，并在状态栏用黄字提示原因。

## 开发

```
src/main.rs     参数解析与子命令（install/uninstall/config/shell-init/shell-install/shell-clean）、
                cwd 文件与 shell 包装、终端生命周期、进程交接
src/config.rs   ~/.config/jk.toml 的读写、校验、列宽检查、openers、默认模板
src/app.rs      浏览状态与按键分发（纯逻辑，不依赖终端）
src/fs.rs       目录读取、排序、文本判定、预览读取
src/ui.rs       三列 + 状态栏 + 标签选择框渲染（直接写 buffer）
scripts/smoke.py     伪终端端到端测试
scripts/build-static.sh  构建 dist/jk 静态二进制
install.sh           免 Rust 安装脚本（优先用 dist/jk）
```

依赖：ratatui 0.30、crossterm 0.29（`use-dev-tty`）、serde + toml、unicode-width。

```sh
cargo test                  # 94 个单元测试
cargo clippy --all-targets  # 无警告
python3 scripts/smoke.py    # 154 项端到端检查，真开一个 pty 敲键盘
```

`scripts/smoke.py` 用临时 `HOME` 和临时目录运行，不会碰真实的配置、`/usr/local/bin` 或 shell 配置。

## 已知限制

- 只做浏览和选择：没有删除、重命名、复制/粘贴。
- 配置文件路径固定为 `~/.config/jk.toml`，不支持其它位置。
- 写标签会重写整个配置文件，注释和排版会丢失。
- `install` 不会修改 `PATH`（有意为之），需要你自己加提示里的那一行。
- shell 包装目前只处理 `~/.bashrc`。
- `scripts/build-static.sh` 只产出 x86_64 的静态二进制。
- 预览不做横向滚动，超长行会被截断（末尾显示 `…`）。
- 断链和不可读的条目会以红色显示，但无法进入。
