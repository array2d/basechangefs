# basechangefs

## 为什么我们痛恨长期维护 fork

只改了 HAMi-core 的一个限流函数，打开 fork 却看到整个项目。想知道我们到底维护了哪些文件，还得找准上游版本做对比。即使没碰那个函数，上游的更新也得反复同步到我们的分支。

我们希望打开自己的仓库，就能看清自己的改动。上游在 `base` 独立演进，`change` 只保留有差异的文件。上游采纳了同样的改动，合并后这份副本就会自动消失。

## 工作原理

**merge 永远没有自己的数据，始终实时反映 base 和 change 两个真实目录。**
唯一额外读取的是 change 各级目录中的 `.basechangefs` 规则文件。merge 不保存规则副本。

Linux FUSE 文件系统。挂载期间可同时编辑三个目录。

- **base** 是上游工作目录。直接修改 base，未提交的内容也能在 merge 中看到。
- **change** 以原路径和原文件名保存定制文件。同路径优先读 change，删除 change 副本后重新显示 base。
- **merge** 是组合视图。写入已有上游文件时，先复制到 change。新文件直接落在 change。通过 merge 删除上游文件会写入排除规则，保留 base。

每次查找、打开、列目录时读取实际目录和当前规则。没有后台同步周期、静态文件清单或完整临时检出。Git 提交号只用于显式合并上游版本。

## 快速开始

需要 Linux、Git、Rust 稳定版、可访问的 `/dev/fuse` 和 `fusermount3`。

```sh
cargo build --release --locked
mkdir -p workspace/merge workspace/build
git clone https://github.com/Project-HAMi/HAMi-core.git workspace/base
git init -b main workspace/change
cd workspace
../target/release/basechangefs init base change
git -C change add .basechangefs
git -C change commit -m "Record upstream commit"
../target/release/basechangefs mount base change merge
```

命令在前台运行。已有 change 仓库时跳过初始化。构建产物建议放在 build，结束时在 workspace 下运行 `fusermount3 -u merge`。

## 并行编辑

路径可见性遵循 change 优先。若 change 已覆盖某个文件，在 base 修改它不会穿透该覆盖。已打开的文件描述符仍指向打开时的文件。编辑器以重命名替换文件后，重新打开路径即可读取新版本。多个进程同时写同一文件遵循 Linux 写入语义，不自动合并并发写入。

关闭最后一个 merge 写入句柄时清理与 base 相同的副本。普通文件比较内容和 Git 可执行位，符号链接比较目标。若路径同时被排除，删除副本后该路径隐藏。

## .basechangefs

唯一的元数据文件。根目录首行由 init 和 rebase 维护，保存上次合并的上游提交号。其余行和子目录中的同名文件使用 Git ignore 风格的规则。

```text
base f401c5152a120f36d30a421c9f754ff743c16913
/test/
*.md
!README.md
```

规则相对所在目录。更深目录优先，同一目录最后一条匹配生效。上例排除根目录 test 和 Markdown 文件，重新纳入 README.md。直接编辑 change 中的规则，下一次路径查询生效。规则只排除 base，change 中的独立文件仍然可见。merge 隐藏 .git 和 .basechangefs。

## 合并上游

卸载后提交 change，确保 base 工作区干净。先更新 base，再显式合并定制文件。

```sh
git -C change status --short --ignored
git -C change add -A
git -C change commit -m "Record local edits"
git -C base pull --ff-only origin main
../target/release/basechangefs rebase base change
git -C change diff
git -C change add -A
git -C change commit -m "Advance upstream"
```

rebase 从 Git 按路径读取旧提交和新提交的内容，结合 change 的文件进行三方合并。需要可快进的历史。遇到内容冲突、上游删除本地修改的文件或者双方新增不同内容，会报告路径。合并检查全部通过才写入结果。可编辑 change 解决冲突，提交后重试。多个文件写入不构成原子事务。更新不会自动提交。

## 边界与测试

仅对受信任的源码目录使用。符号链接遵循系统路径解析，挂载不提供安全沙箱。空目录不随 Git 提交，不支持硬链接、特殊设备和扩展属性。

```sh
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
```

集成测试在临时 Git 仓库中执行真实挂载，需要当前用户拥有 FUSE 挂载权限。
