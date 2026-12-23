# basechangefs

两个 Git 仓库，一个可编辑的 Linux FUSE 源码视图。适合持续跟进上游、独立维护少量定制文件的项目。

- **base** 存放完整上游代码。工具只读已提交的版本。
- **change** 按原目录、原文件名保存新增或修改过的完整文件。第一次写入时复制，后续写入直接落到 change。
- **mount** 显示两个仓库的组合结果，不显示 Git 元数据和规则文件。

例如，定制 HAMi-core 的一个文件后，change 的 Git 文件列表如下。

```text
.basechangefs
src/multiprocess/multiprocess_utilization_watcher.c
```

**相同副本自动删除。** 挂载、最后一个写入句柄关闭、更新上游时会清理重复文件。普通文件比较内容和 Git 可执行位，符号链接比较目标。只改时间不会产生持久差异。

## 快速开始

需要 Linux、Git、Rust 稳定版、可访问的 `/dev/fuse` 和 `fusermount3`。

```sh
cargo build --release --locked
mkdir -p workspace/mount workspace/build
git clone https://github.com/Project-HAMi/HAMi-core.git workspace/base
git init -b main workspace/change
cd workspace
../target/release/basechangefs init base change
git -C change add .basechangefs
git -C change commit -m "Pin upstream"
../target/release/basechangefs mount base change mount
```

挂载在前台运行。在另一个终端进入 workspace，编辑 mount 下的文件，构建产物放在 build。已有 change 仓库可跳过 init，base 必须包含锁定的提交。请勿在挂载期间从外部修改 change。

## .basechangefs

唯一的元数据文件。根目录首行是 `base`、空格及上游完整提交号，由 init 和 rebase 写入。下例展示根目录规则。

```text
base f401c5152a120f36d30a421c9f754ff743c16913
/test/
*.md
!README.md
```

每个 change 子目录都可放同名文件，子目录文件只写匹配规则。按 Git ignore 风格匹配，开头的斜线相对于规则所在目录。同一目录最后一条匹配生效，更深目录的匹配优先。卸载后编辑规则，再挂载生效。

- 默认显示 base，存在 change 文件时优先显示 change。
- 命中排除规则后，隐藏 base 对应文件，保留独立的 change 文件。若副本和 base 一致，副本删除，路径隐藏。
- `!` 重新纳入上游同步。上例排除根目录 test 和 Markdown 文件，重新纳入 README.md。
- 在 mount 删除上游文件时，在对应目录追加精确排除规则。删除仅存在于 change 的文件不会添加规则。若要重新显示已排除的上游文件，移除对应规则或追加反向规则。

## 提交和更新

```sh
fusermount3 -u mount
git -C change status --short --ignored
git -C change add -A
git -C change diff --cached
git -C change commit -m "Record local edits"
git -C base pull --ff-only origin main
../target/release/basechangefs rebase base change
git -C change diff
git -C change add -A
git -C change commit -m "Advance upstream"
```

更新需要干净的 change 仓库和可快进的上游历史。工具依据旧 base、change 和新 base 对同路径文本执行三方合并。上游吸收了本地修改时自动清理副本。被排除的本地文件独立维护。

内容冲突、上游删除了本地修改的文件、双方新增不同内容等情况会报告路径。全部合并检查通过后才写入结果。冲突时可以挂载旧版调整改动，提交 change 后重试。上游重命名需要人工核对。更新不自动提交，多个文件的写入不是一个原子事务。

## 边界与测试

仅对受信任的仓库使用。挂载时临时检出锁定的 base，更新时临时检出新旧两个版本，需要足够的临时空间。请勿在挂载期间清理上游 Git 对象。挂载不提供安全沙箱，符号链接遵循系统路径解析。空目录不随 Git 同步，不支持子模块、硬链接、特殊设备和扩展属性。上游保留名为 `.basechangefs` 的路径不可用。

```sh
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
```

集成测试使用临时 Git 仓库和真实 FUSE 挂载，要求当前用户有挂载权限。
