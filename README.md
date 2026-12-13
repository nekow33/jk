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
j/k move  h/l up/down  Enter open  / search  . hidden  O bookmark  o bo… project · dir · now
```

左列是父目录（当前目录那一行高亮），中列是当前目录（光标所在行高亮），右列是预览：
光标在目录上显示它下一层的内容，在文本文件上显示文件内容，其它情况留空。
进入文件系统根目录 `/` 时没有上层可显示，左列会自动隐藏、宽度让给中列。

## 特性

- **三列浏览 + 预览**：文本预览带行号（最多 500 行 / 256 KiB），目录预览显示下一层。
- **纯键盘**：`j k h l` 浏览，`g G`、`PgUp/PgDn`、`Ctrl-d/u` 快速移动。
- **`:` 路径跳转**：输入路径直接跳过去，`Tab` 补全、候选循环、`~` 展开。
- **`/` 子串搜索**：边输入边跳转、忽略大小写，总是从列表第一项开始找；`Enter` 保留结果，`Esc` 回到原位，
  无匹配时 `no match` 就显示在输入文字后面。
- **`f` + fzf 模糊搜索**（需 `fuzzy_search = true` 和 fzf 0.34+）：搜索**当前目录及所有子目录**，
  fzf 画在终端底部的浮层里，浮层高度跟着匹配数变、上限由 `[fzf] height` 配置（默认 40%）；
  缩小窗口时让出来的行立刻显示 jk 自己的内容，选中目录就在 jk 里进去，选中文件就像回车一样打开，
  编辑器打不开的文件则跳到它所在的目录。
- **标签**：`O` 保存当前目录，`o` 打开列表跳转；列表首行是当前目录，再按一次 `o` 就退出到该目录。
- **文件管理**：`v` 进入选择模式（`j`/`k` 扩选、再按 `v` 切单行模式），`d` 删除 / `c` 复制（各按两次确认），
  `p` 再按 `d`/`c` 粘贴；重名自动变成 `name.1`、`name.2`；删除只在本次运行内可撤销，jk 退出即永久生效。
- **按后缀打开**：`[openers]` 里配好 `pdf = "/usr/bin/zathura"`，回车交给对应程序。
- **编辑后回到 jk**（可选）：`return_after_edit = true` 时编辑器/opener 作为子进程运行，退出后回到原来的
  jk 界面并刷新目录；默认仍是用编辑器替换 jk。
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

（`f` 里选中编辑器打不开的文件不算退出：jk 会跳到它所在的目录，见上面 `f` 一节；
`return_after_edit = true` 时编辑文本文件也不退出，jk 会等编辑器结束再回来。）

文本文件和 `[openers]` 命中项默认是通过 `exec` 把 jk 进程**原地替换**成目标程序的：编辑器一启动，jk 就不存在了，
`ps` 里只剩 `nvim` / `zathura`，不会留后台进程，shell 的作业控制也保持正常。
打开 `return_after_edit` 时改为子进程等待（见下面的「行为细节」）。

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
| `/` | 按子串搜索当前目录，边输入边跳转（总是从列表第一项开始找） |
| `f` | 用 fzf 模糊搜索当前目录及所有子目录（`fuzzy_search = true` 时才可用） |
| `O` | 把当前目录存成标签，写入配置文件 |
| `o` | 列出标签并跳转；列表首行是当前目录，再按一次 `o` 退出到该目录 |
| `v` | 进入选择模式：`j`/`k` 扩展选择，再按 `v` 切换单行模式，`V` 回到范围模式，`d` 删除 / `c` 复制（再按一次确认），其它键退出 |
| `p` | 粘贴：`pd` 粘贴删除的、`pc` 粘贴复制的；重名自动加 `.1`、`.2` |
| `Enter` | 目录 / 非文本文件：输出路径并退出；文本文件或 `[openers]` 命中项：替换成目标程序（`return_after_edit = true` 时改为等它退出后回到 jk） |
| `q` / `Esc` / `Ctrl-C` | 退出，同一个键连按两次（3 秒内）才生效 |

第一次按退出键只会在状态栏提示 `press q again to quit`；3 秒内再按同一个键才退出，按别的键就作废。

### `:` 输入行

- `Enter`：目标是目录就进去；是文件就跳到它所在的目录并选中它；
- 相对路径按当前目录解析，`~` 展开为 `$HOME`；
- `Tab`：唯一匹配直接补全（目录自动补 `/`），多个匹配先补公共前缀，再按 `Tab` 在候选间循环，右侧显示 `N matches`；
- 路径不存在时右侧显示 `no such path: ...`，输入行保持打开可修改；
- `Esc` / `Ctrl-C` 取消，`Ctrl-U` 清空，`Backspace` 删字符。

### `/` 搜索行

- 边输入边匹配：光标跳到当前目录里**第一个名字包含该子串**的条目（忽略大小写），**总是从列表第一项开始找**，
  和按下 `/` 之前光标在哪无关；
- 没有匹配时，`no match` 会**紧跟在输入文字后面**显示（`/zzz  no match`），输入行保持打开，可以继续改；
- `Enter`：保留结果并关闭输入行；`Esc` / `Ctrl-C`：关掉并把光标放回按下 `/` 时的位置；删空输入也回到原位。

### `f`：fzf 模糊搜索

需要 `fuzzy_search = true`，并且系统里装了 **fzf 0.34+**。按下 `f` 后：

- 搜索范围是**当前目录和它的所有子目录**，候选显示为相对路径：`one/`、`one/two/`、`one/two/deep.bin`，目录带 `/`；
- 隐藏项跟随 `show_hidden` / `.` 开关；指向目录的符号链接会被列出，但**不会递归进去**（避免绕圈）；
- 候选数量不设上限；遍历和把候选喂给 fzf 是**同时进行**的，列表边扫边出现，也不会因为树很大而多占一份内存；
- jk **不会退出**：fzf 画在终端底部的一块区域里，上方始终是 jk 自己的三列；
- 这块区域的高度跟着匹配数走：`min(候选数, 上限) + 2` 行（`+2` 是提示行和信息行），**上限**由
  `[fzf] height` 决定（默认屏高的 40%）。输入把候选筛少时区域会**一起缩小**，让出来的行立刻变回 jk 的内容，
  不会留白；
- fzf 的提示符是 `f: `，`Ctrl-n` / `Ctrl-p` 上下选择，`Enter` 选中，`Esc` / `Ctrl-C` 直接退出 fzf；
- 选中**目录**：在 jk 里直接进入该目录（jk 不退出，也不向 shell 交路径）；
- 选中**文件**：文本文件进编辑器、命中 `[openers]` 交给它（`return_after_edit = true` 时和回车一样，程序退出后回到 jk；
  默认是 `exec` 替换进程）；**编辑器打不开的文件（二进制等）不会退出 jk**，
  而是跳到它所在的目录、把光标放到这个文件上，方便继续操作；
- `fuzzy_search = false`（默认）时 `f` 完全没有作用；开了配置但机器上没装 `fzf`，按 `f` 只在状态栏提示
  `fzf not found`，界面不变。

`/` 搜索不依赖 fzf，和 `fuzzy_search` 无关，随时可用。

### 选择模式与文件管理（`v` / `p`）

正常模式按 `v` 进入选择模式，当前行被选中，状态栏显示 `SELECT n items`，被选中的行有底色标记。

| 键 | 作用 |
| --- | --- |
| `j` / `k` | 范围模式：向下/向上扩展选择（选中集合是起始行到光标行之间的所有行，往回走就缩小） |
| `v` | 第一次按切换成**单行模式**（`j`/`k` 只移动光标）；单行模式下按 `v` 选中/取消光标所在行 |
| `V` | 只对单行模式有效：回到**范围模式**，以当前光标行为新起点（已选中的行保留，之后按 `j`/`k` 才按新范围重算）；范围模式下按它不做任何事 |
| `d` | 删除选中项；3 秒内再按一次 `d` 才执行，按其它键取消确认、仍留在选择模式 |
| `c` | 复制选中项；确认方式同上（再按一次 `c`） |
| 其它键 | 退出选择模式，什么都不执行 |

删除和复制是**两个独立的缓冲区**，各自保存「最近一次」的内容（新的删除替换旧的删除，新的复制替换旧的复制）。

正常模式按 `p` 打开粘贴提示：

```
paste: d deleted (2) · c copied (5) · any other key cancels
```

- `pd`：把最近一次删除的内容移回**当前目录**；`pc`：把最近一次复制的内容复制到当前目录；
- 没有内容的那一项按了没反应（提示不会关，可以接着按另一个键）；按其它键取消；
- 复制缓冲区可以**连续粘贴多次**；删除缓冲区粘贴一次后就空了（东西已经移回）。

细节：

- **重名**：目标已有同名项时，新的名字是 `foo.txt.1`、`foo.txt.2`……（后缀加在完整文件名末尾），目录也一样（`dir` → `dir.1`）。
- **删除到哪里**：先移到 `~/.cache/jk/trash-<pid>-<时间>/`，同一文件系统上是瞬时 `rename`；跨文件系统（如 `/mnt/c`）会自动退化为「复制 + 删除原项」。
- **退出即销毁**：jk 正常退出时删掉整个 trash，删除才真正永久生效；`Enter` 打开编辑器/opener 时（`exec` 替换或 `return_after_edit` 的子进程）**交接前也会先清空 trash**。崩溃或被 `kill -9` 时残留的 trash 会在下一次启动时（超过 24 小时后）清理掉。
- **复制**只记住源路径，`pc` 时才真正复制；目录递归复制，符号链接按链接复制（不跟随目标），FIFO/socket/设备节点不会被复制。
- 目录不能复制到它自己的子目录里，会提示 `cannot copy ... into itself`。
- 个别条目失败（权限不足等）不影响其它条目，状态栏会汇总 `N failed: <原因>`。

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

# 编辑器/opener 作为子进程运行，退出后回到 jk（默认 false：编辑器替换 jk）
return_after_edit = false

# 是否允许 f 用 fzf 模糊搜索当前目录（需要系统里装了 fzf）；/ 搜索不受影响
fuzzy_search = false

# 标签：按 O 写入，也可以手写
bookmarks = ["/etc", "~/Documents"]

# 三列宽度，单位百分比，三者之和必须正好是 100
[columns]
left = 25
middle = 25
right = 50

# f 的浮层最多占屏幕多高（百分比，1-100）；默认 40
[fzf]
height = 40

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
- `fuzzy_search` 默认 `false`：打开后 `f` 才会启动 fzf；机器上没有 fzf 时只提示、不做事；
- `[fzf] height` 是浮层的**上限**，1-100 之外的值会提示并退回 40；实际高度还会被候选数限制，至少 3 行；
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
- **按需判定**：列目录时每个条目只做一次 `lstat`，**不预读文件内容**；「是不是文本」只在条目被预览、被回车、
  或出现在可见行时才算，结果就记在条目上。这样十万个文件的目录也不会因为逐个嗅探而卡住。
- **只画可见行**：三列的渲染都只处理窗口内的行，空闲时不重绘：十万条的目录空闲 CPU 为 0，按键也和十个条目一样快。
- **父目录列**：父目录列表只在当前目录本身变了（比较目录的 mtime）时重读，所以在超大目录里上下移动不会反复扫描父目录。
- **预览复用**：预览内容放在 `Rc` 里，来回移动光标只是复用同一个预览，不复制它的行或条目。
- **预览上限**：文本 500 行 / 256 KiB（读到够 500 行就停），目录 200 条（只对前 200 条取元数据，其余只计数）；
  标题栏显示真实总数和是否截断。最近 8 个预览会被记住，上下移动来回看不重复读盘。
- **宽度处理**：全程按 Unicode 显示宽度计算，控制字符替换为空格，Tab 展开为 4 格。
- **打开优先级**：`[openers]` 命中 → 配置里的 `editor` → `$VISUAL` / `$EDITOR` → 什么也不做（直接交路径）。
  默认用 `exec` 替换进程（`return_after_edit = true` 时改为子进程等待），程序启动不了时才退化为「打印错误 + 交出路径」。
- **`return_after_edit`**：打开后编辑器/opener（回车和 `f` 选中文件走的都是同一条路）改为**子进程**运行，jk 让出终端（退出备用屏幕、关 raw mode），
  程序退出后重新接管并整屏重绘，再重新读取当前目录（光标原位、预览刷新）；子进程的 stdin/stdout/stderr
  都指向 `/dev/tty`，所以 `cd "$(jk)"` 这种 stdout 是管道的情况下编辑器也能正常工作。
  没装可用的编辑器时只在状态栏报错，jk 不退出。
- **删除与复制**：删除先移进 `~/.cache/jk/trash-…`（同文件系统 `rename`，跨文件系统复制+删除），`pd` 再移回；
  复制只记路径，`pc` 时才复制。两个缓冲区各自只保留最近一次，jk 退出（以及 `exec` 交接前）就清空。
- **粘贴命名**：目标已存在同名项时依次尝试 `name.1`、`name.2`、…，后缀在完整文件名末尾。
- **终端状态**：无论正常退出还是 panic，都会恢复 raw mode、退出备用屏幕并重新显示光标。
- **退出码**：0 为正常；参数错误、路径不存在、`uninstall` 遇到同名但非 jk 的文件时为 1。

## 常见问题

**首次运行 `jk` 后 shell 没有 cd？**
自动安装的包装只对之后启动的 shell 生效。在当前 shell 执行一次 `eval "$(jk shell-init)"` 即可，不用重开终端。

**`jk` 报 `No such file or directory`，但 `which jk` 有路径？**
shell（bash/zsh）缓存了旧的命令路径。执行 `hash -r` 清掉缓存即可，`jk install` / `uninstall` 也会打印这条提示。

**配置文件写坏了会怎样？**
不会导致启动失败：坏掉的部分退回默认值，并在状态栏用黄字提示原因。

**按 `f` 没反应？**
`fuzzy_search` 默认是 `false`，在 `~/.config/jk.toml` 里改成 `true`，重新打开 jk 即可。

**按 `f` 提示 `fzf not found`？**
安装 fzf（Arch 用 `pacman -S fzf`，Debian/Ubuntu 用 `apt install fzf`），需要 **0.34 或更新**；装好后重新打开 jk。

## 开发

```
src/main.rs     main 与分发：浏览入口、路径回显、`jk config`、退出时的交接
src/cli.rs      参数解析（子命令/选项）与 `--help` 文本
src/install.rs  `jk install` / `jk uninstall` 与 `$PATH` 查找
src/shell.rs    shell 包装：生成、写入 ~/.bashrc、清理，以及缓存目录的定期清扫
src/cwd_file.rs 把退出目录写回 shell 的 cwd 文件
src/tui.rs      终端生命周期（备用屏幕、raw mode、事件循环）、`f` 的编排与整屏重绘
src/program.rs  把终端交给编辑器/opener：`exec` 替换或子进程等待
src/config.rs   ~/.config/jk.toml 的读写、校验、列宽/浮层高度检查、openers、默认模板
src/app.rs      浏览状态与按键分发（纯逻辑，不依赖终端）、选择模式与两个缓冲区
src/fs.rs       目录读取、排序、文本判定、预览读取、f 用的递归遍历
src/ui.rs       三列 + 状态栏 + 标签选择框 + 选择高亮 + f 浮层渲染（直接写 buffer）
src/fzf.rs      把 fzf 放进一条独立 pty，解析它的屏幕、按匹配数裁剪并画进 jk 的帧
src/ops.rs      删除/复制/粘贴：trash 目录、递归复制、重名处理
scripts/smoke.py     伪终端端到端测试（含一个 ANSI 屏幕回放器）
scripts/build-static.sh  构建 dist/jk 静态二进制
install.sh           免 Rust 安装脚本（优先用 dist/jk）
```

依赖：ratatui 0.30、crossterm 0.29（`use-dev-tty`）、serde + toml、unicode-width。
`src/fzf.rs` 只用 std（几处 `extern "C"` 调 `posix_openpt/setsid/ioctl` 开 pty），没有新增 crate。

```sh
cargo test                  # 172 个单元测试
cargo clippy --all-targets  # 无警告
python3 scripts/smoke.py    # 256 项端到端检查，真开一个 pty 敲键盘
```

`scripts/smoke.py` 用临时 `HOME` 和临时目录运行，不会碰真实的配置、`/usr/local/bin` 或 shell 配置。

## 已知限制

- 没有重命名/移动/新建文件，也没有回收站：删除只在本进程内可撤销（`pd`），jk 退出后就真的没了。
- 配置文件路径固定为 `~/.config/jk.toml`，不支持其它位置。
- 写标签会重写整个配置文件，注释和排版会丢失。
- `install` 不会修改 `PATH`（有意为之），需要你自己加提示里的那一行。
- shell 包装目前只处理 `~/.bashrc`。
- `scripts/build-static.sh` 只产出 x86_64 的静态二进制。
- 预览不做横向滚动，超长行会被截断（末尾显示 `…`）。
- 断链和不可读的条目会以红色显示，但无法进入。
- 复制/删除大目录是**同步**进行的，过程中界面会停住，没有进度条。
- 删除的临时文件放在 `~/.cache/jk`，跨文件系统删除会退化成复制+删除，可能较慢。
- 崩溃或被 `kill -9` 时 trash 会残留，下次启动超过 24 小时后才会清理。
- `f` 的浮层需要 fzf 0.34+（自适应高度）；大小上限 3 行到 100%，默认 40%。
- `f` 会递归整棵树，候选**不设数量上限**：超大目录（如 `/`、`/usr`）第一次按 `f` 时列表会边扫边出现，
  扫描期间 fzf 窗口里暂时只有已经找到的条目。
- 指向目录的符号链接会被列出但不会递归进去，所以链接里的内容搜不到。
- fzf 打开期间**改变终端大小不会立刻跟随**，退出后 jk 会重新排版。

## 许可

MIT，见 [LICENSE](LICENSE)。
