# basechangefs

在 Linux 上把两个独立的 Git 仓库组合为一个可编辑的 FUSE 源码视图。适用于持续跟进上游的定制开发。

- **base** 保留完整上游历史。工具只读取已提交的版本，忽略工作区改动。
- **change** 只需跟踪 `base-commit` 和 `changes.patch`。前者锁定上游提交，后者记录行级差异、文件增删、重命名和可执行位。二进制内容使用 Git 二进制补丁。
- **mount** 是临时组合视图。通过挂载点编辑，直接在 change 仓库审核和提交。挂载点不暴露 Git 元数据。

## 快速开始

需要 Linux、Git、Rust 稳定版、可访问的 `/dev/fuse` 和 `fusermount3`。只对受信任的仓库使用。构建时请将产物放在挂载点外。

```sh
cargo build --release --locked
mkdir -p workspace/mount workspace/build
git clone https://github.com/Project-HAMi/HAMi-core.git workspace/base
git init -b main workspace/change
cd workspace
../target/release/basechangefs init base change
git -C change add base-commit changes.patch
git -C change commit -m "Pin upstream"
../target/release/basechangefs mount base change mount
```

挂载命令在前台运行。在另一个终端进入 workspace，编辑 mount 下的文件。关闭编辑器或同步文件后检查补丁。

```sh
cat change/changes.patch
fusermount3 -u mount
git -C change diff
git -C change commit -am "Record local edits"
```

已有 change 仓库时跳过 init。base 必须包含锁定的提交与对象。每份 change 同时只允许一次挂载或更新。

## 跟进上游

```sh
git -C base pull --ff-only origin main
../target/release/basechangefs rebase base change
git -C change diff
git -C change commit -am "Advance upstream"
```

更新需要先卸载、提交 change，并确保新 base 是旧提交的后代。工具在临时检出目录用 `git apply --3way` 合并，成功后重建补丁。更新不会自动提交。冲突时命令报告路径并退出，原有两份文件保持不变。重新挂载仍可编辑旧版本。对照新 base 修改冲突部分，提交 change 后再更新。

## 存储和边界

挂载期间临时目录保存完整工作树，借用 base 的 Git 对象。请留出足够的临时空间，不要在挂载期间清理 base 的历史对象。没有后台轮询。上游更新由使用者显式触发。

文件同步、关闭及目录项变动会触发整棵工作树的差异计算。包括被忽略的文件，不要在挂载目录放密钥、编译产物或编辑器缓存。变更恢复原样后补丁相应消失。补丁按单文件原子替换。更新期间两个文件并非跨文件原子提交，若意外中断，可在确认没有待保留编辑后从 change 的上一次提交恢复两份文件。

遵循 Git 的文件语义。空目录和完整的 Unix 权限不持久化，不支持子模块、硬链接、扩展属性及特殊设备。符号链接遵循系统路径解析，挂载不提供安全沙箱。通过 fusermount3 正常卸载，强制终止可能丢失未同步的编辑并遗留临时目录。

## 测试

```sh
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
```

集成测试使用临时 Git 仓库及真实 FUSE 挂载，要求当前用户拥有挂载权限。
