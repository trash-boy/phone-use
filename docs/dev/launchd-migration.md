# macOS 用户服务的 launchd 标签迁移

新装服务使用 `io.github.trash-boy.phone-use`。旧安装可以继续使用 `io.github.derrors.phone-use`，正常升级不会自动改标签。迁移只处理当前用户 `~/Library/LaunchAgents` 内的旧版 Phone Use 自管服务，覆盖默认守护进程、`.viewer`、`.instance.<name>` 和 `.instance.<name>.viewer`。请从默认实例运行，去掉 `--instance` 和 `PHONE_USE_INSTANCE`。

## 先预览

```sh
phone-use service migrate-launchd
```

命令列出每个旧标签、新标签和计划动作。预览只读文件、进程信息和 launchd 状态，不启停服务，不修改文件，也不连接设备。已迁移完成时再次运行会提示没有旧标签。

开发版和已安装的可执行文件路径不同时，可以指定要核对的绝对路径。此选项只允许预览。

```sh
target/debug/phone-use service migrate-launchd --installed-binary "$HOME/.local/bin/phone-use"
```

## 在维护窗口执行

先将已安装程序升级到包含此命令的版本，确认没有活动任务，用安装服务的同一可执行文件运行。若安装在其他位置，请按实际路径替换。

```sh
"$HOME/.local/bin/phone-use" service migrate-launchd --apply
"$HOME/.local/bin/phone-use" service migrate-launchd
"$HOME/.local/bin/phone-use" service status
"$HOME/.local/bin/phone-use" instance list
```

执行会重新检查整个批次，加锁排除升级和实例增删。涉及运行中服务时，使用守护进程已有的 `update-intent` 机制临时阻止新任务，再核对各实例的控制接口、身份和任务列表。任务正在创建、运行、暂停、等待、人工接管或状态无法确认，都会在停服前退出。预览不会做这一步。

迁移前会记录每个运行中实例的身份、控制套接字和 Viewer 端口。默认实例使用当前的套接字和 `PHONE_USE_VIEWER_PORT`（默认 `8200`），命名实例使用登记的套接字、端口和实例 ID。运行中的 Viewer 也要在停服前通过身份检查。即使只迁移 Viewer，也需要守护进程响应，才能确认任务状态。

运行中的服务会短暂停机。每个服务都先卸载旧标签，确认旧进程退出后才发布新 plist。未加载的服务保持未加载。每次启动后，工具会等待进程稳定，并在约 10 秒的窗口内重试本地接口检查。整个批次完成后还会复查，全部通过才清理备份。

- 守护进程必须通过预期的控制套接字响应。快照中的 PID 必须与 launchd 当前报告的 PID 一致，实例名、实例 ID、套接字路径和共享数据根目录也必须与迁移前一致。
- Viewer 必须在预期端口响应本机 HTTP 请求。工具不发送登录令牌，通过 `X-Phone-Use` 和 `X-Phone-Use-Instance` 响应头核对服务类型、实例名和实例 ID。

工具解析并重新写出 XML plist，只改变顶层 `Label` 和文件名，保留其余设置和访问权限。原文件的注释、排版和二进制格式可能改变。已加载但未运行的服务、存在 launchd 标签覆盖设置的服务、发生新旧冲突或无法确认归属的服务都会阻止迁移。Homebrew 管理的服务不在迁移范围内。

## 失败处理

接口持续无响应、身份不符或执行中发生其他错误时，工具会按相反顺序撤回已做的改动，恢复原文件和原先运行的服务。无法确认新进程已退出时，不会冒险同时启动旧服务。恢复后会按相同标准检查旧服务，使用恢复后的 PID。即使 launchd 显示进程已运行，只要无法确认接口就绪，工具仍会报告 `Rollback incomplete` 并保留备份。

若提示 `Rollback incomplete` 或上次进程异常中断，保留 `~/Library/LaunchAgents/.phone-use-migration/` 目录并检查其中以旧标签命名的原文件。该目录存在时会阻止再次迁移和常规自管服务变更。

用 `launchctl print "gui/$(id -u)/<完整标签>"` 分别核对新旧标签的路径和进程，结合 `plutil -p <文件路径>` 检查原文件及现有 plist。确认每个角色只保留一份定义、至多一个运行中的服务，且没有进行中的迁移，再将备份目录移出 `LaunchAgents`。若异常中断遗留了任务阻塞标记，确认没有更新或迁移在执行后运行 `phone-use update recover`。不要直接删除未知服务或覆盖已有 plist。
