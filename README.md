# basechangefs

## 为什么我们痛恨长期维护 fork

假设我们只改了 Linux 内核里一个驱动的几个文件。打开 fork，看到的却是整棵内核源码树。想知道哪些文件由我们维护，还得找准上游版本做对比。即使那个驱动没变，也得反复把上游更新同步到自己的分支。

我们希望打开自己的仓库，就能看清自己的改动。上游在 `base` 独立演进，`change` 只保留有差异的文件。上游采纳了同样的改动，下一次挂载会清理重复的普通副本。

## 工作原理

**merge 永远没有自己的数据，始终实时反映 base 和 change 两个真实目录。** 它还会读取 change 各级目录中的 `.basechangefs`，不保存规则副本。

basechangefs 是 Linux 上的 FUSE 文件系统，只有一个命令。

```sh
basechangefs mount base change merge
```

- **base** 存放上游 Git 工作目录。
- **change** 按原路径保存自己的文件和读取规则。
- **merge** 提供可编辑的组合视图。默认先读 change，缺失时读 base。写入上游文件时先复制到 change。删除覆盖文件会重新显示 base。只能删除或移动 change 的文件。

三个目录可以同时编辑。打开路径时直接读取当前文件和规则。已打开的文件描述符仍指向原文件。没有静态文件清单或后台同步周期。

## 安装和挂载

需要 Linux、Git、Rust 稳定版、可访问的 `/dev/fuse` 和 `fusermount3`。在 Ubuntu 上可用 `sudo apt install fuse3 git build-essential` 安装系统依赖。

```sh
cargo install --locked --git https://github.com/array2d/basechangefs --tag v0.1.0 basechangefs
```

把 `UPSTREAM_URL` 设为上游 Git 仓库地址。在空目录运行以下命令，已有两个仓库时跳过前两行。

```sh
git clone "$UPSTREAM_URL" base
git init -b main change
mkdir -p merge
basechangefs mount base change merge
```

挂载在前台运行。在另一终端进入同一目录，编辑 merge 下的文件，用 `git -C change status --short` 查看改动。结束时运行 `fusermount3 -u merge`。

## 选择路径的读取层

首次挂载时，若缺少 `change/.basechangefs`，程序会记录当时的上游提交号，并生成默认路径。已有配置保持原样。以下是路径规则示例。

```text
base /LICENSE
base /LICENSE.*
change /src/**
base /src/main.rs
```

- `base` 只显示上游版本，禁止通过 merge 写入。
- `change` 只显示定制版本，允许通过 merge 创建和修改。
- 指定层缺少文件时，该路径隐藏。示例中 `src/main.rs` 读 base，其他 src 文件读 change。
- 路径以配置所在目录为起点。子目录规则优先，同一文件内最后一条匹配生效。修改后下次查找生效。

默认从 base 读取根目录的 AUTHORS、COPYING、COPYRIGHT、LICENCE、LICENSE、NOTICE 及其带点扩展名的文件。change 自己的许可证可以独立提交。merge 隐藏 `.git` 和 `.basechangefs`。

## 更新与去重

在 base 中自行更新上游，在 change 中自行提交定制文件。首行的上游提交号仅供追溯。上游和定制层同时修改同一文件时，需要自行合并内容。

挂载时和最后一个 merge 写入句柄关闭时，程序会删除与 base 相同的默认覆盖副本。普通文件比较内容和可执行位，符号链接比较目标。显式指定读取层的文件保留各自的副本。

## 边界与测试

仅对受信任的源码目录使用。符号链接遵循系统路径解析，挂载不提供安全沙箱。空目录不随 Git 提交，不支持硬链接、特殊设备和扩展属性。

在源码目录执行测试。集成测试使用临时 Git 仓库和真实 FUSE 挂载。

```sh
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
```

## 许可协议

[MIT License](LICENSE)
