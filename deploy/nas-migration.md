# NAS 旧堆栈命名迁移（P1）

`deploy/nas-migration.py` 在 NAS 本机一次处理一个已有堆栈。默认只读预览。先在验收环境观察，生产另排窗口，单独授权。迁移不发布版本、不切流量、不运行 `compose up/down`、不重启或重建容器，也不连接 SSH、修改反代、隧道命令、账户和 AI 桥接配置。

| `--stack` | 既有目录、Compose 项目和 control 容器 | 新目录入口和 control 容器 | 新网关镜像别名 |
| --- | --- | --- | --- |
| `acceptance` | `iphone-control-v2` | `phone-use-acceptance` | `phone-use-acceptance:<原标签>` |
| `production` | `iphone-control` | `phone-use` | `phone-use:<原标签>` |

只有验收的 `tunnel` 服务跟随改名，从 `iphone-control-v2-tunnel` 到 `phone-use-acceptance-tunnel`。隧道镜像不变。生产的其他服务、其他项目和其他隧道均保持原名。

## 执行前

- 在有 Python 3.9+、Docker CLI 和 Compose v2 的 Linux NAS 上使用可信的本地堆栈。脚本固定访问 `/var/run/docker.sock`，需要本机 Docker 权限和目录读取权限，执行写操作还需要根目录和堆栈目录的写权限。请使用物理绝对路径。不要对含远程 include、外部配置生成器等外部输入的 Compose 项目运行此工具。
- 暂停自动部署、镜像更新和 NAS 管理器的自动发现或同步。确认它不会把新符号链接注册成另一个项目。脚本在 stacks 根目录上用 `flock` 互斥同类操作，其他写入者不会自动遵守这个锁。Docker 打标签没有原子的“仅在不存在时写入”选项，操作期间必须独占变更窗口。
- 使用同一本机账户执行迁移与回退，确保旧目录仅受可信人员控制。文件系统须支持硬链接、同目录原子替换、文件和目录的 `fsync`。保留旧目录下的 `.nas-migration.json`，不要编辑、复制到其他堆栈、加入版本库或公开它。记录的校验和用于发现损坏，无法防止有目录写权限的人伪造记录。
- 私下备份原始 Compose 和环境文件，记录原容器 ID、镜像 ID 和健康状态。核对脚本、监控、命令、环境值、反代和其他堆栈是否依赖旧容器名。若有依赖，先协调处理再执行。脚本检查常见 Compose 容器引用，无法推断外部依赖。不要把 `.env`、完整 `inspect`、`compose config` 或隧道参数放入工单和日志。
- 基础文件须为目录内唯一的 `compose.yaml`、`compose.yml`、`docker-compose.yaml` 或 `docker-compose.yml`，没有现成的标准 override。默认加载与单文件结果须一致。项目名须与旧目录同名，待改容器必须正在运行，使用 `host` 网络，Compose 标签须匹配项目、服务、物理目录和该单一文件。验收须恰有 `control` 和 `tunnel`。生产可含额外服务。脚本不继承当前 shell 的 Compose 变量，保留 `PATH` 和 `HOME`，由 Compose 自行加载项目 `.env`。
- 网关须使用带显式标签的本地单段镜像名，或原 NAS 构建使用的 `migration/iphone-control:<标签>`、`migration/iphone-control-v2:<标签>`（别名保留 `migration/` 和原标签，例如 `migration/phone-use-acceptance:<标签>`）。原标签必须指向正在运行的镜像 ID。目标标签已指向同一 ID 时复用。路径、容器名、镜像 ID、挂载、配置或归属冲突时停止。其他带仓库路径、摘要或自定义项目名的部署请另行评估，不要为通过检查而改生产配置。

## 预览与执行

以下以 `/opt/stacks` 为示例，请替换为实际 stacks 根目录。`--root`、`--stack` 均为必填。预览只运行本地 Compose 配置解析和 Docker 查询，捕获原始输出，成功返回 0，检查失败返回 1，参数错误返回 2。

```sh
python3 -I deploy/nas-migration.py --root /opt/stacks --stack acceptance
# 核对预览后，在验收窗口执行
python3 -I deploy/nas-migration.py --root /opt/stacks --stack acceptance --apply
```

所有预检通过后，工具在首次变更前独占创建权限为 `0600` 的 `.nas-migration.json`。它保存堆栈名、每个待改服务的原容器 ID、镜像 ID、`StartedAt`、配置与覆盖文件的 SHA-256 摘要和操作进度。配置摘要涵盖基础文件的物理路径、原始内容及 Compose 插值后的完整配置。记录不保存原始配置、环境变量、隧道命令或完整 Docker 输出。预览不写记录。已有记录时禁止重复正向迁移。

工具按运行中的网关镜像 ID 增加本地别名，保留旧标签。在旧目录独占创建 `compose.override.yaml`，仅声明原项目名、目标容器名和网关镜像别名。工具先用内存中的覆盖文件比较完整 Compose 解析结果，写入后再次验证默认配置。随后创建相对符号链接 `phone-use-acceptance -> iphone-control-v2` 或 `phone-use -> iphone-control`，再按已核对的容器 ID 执行 `docker container rename`。每次改名前和改名后复查容器 ID、镜像 ID、启动时间、运行状态和绑定挂载（含读写模式）。复查失败时停止后续操作，保留恢复记录。真实目录不搬动，`./logs`、`./runtime`、绝对路径共享账户和 AI socket 继续使用原路径。原 Compose、`.env`、服务键、网络和项目资源不变。

核对验收容器 ID、镜像 ID 和启动时间与执行前一致，核对原挂载、日志写入、既有健康检查和验收隧道连通性。确认生产保持原状。以下命令只显示必要字段。

```sh
docker --host unix:///var/run/docker.sock container inspect --format '{{.Name}} {{.Id}} {{.Image}} {{.State.StartedAt}} {{.State.Status}}' phone-use-acceptance phone-use-acceptance-tunnel
```

生产有独立保护，正向和回退写入均需 `--apply --confirm-production`。生产验证时仅检查 `phone-use` 及原有依赖健康状态。

```sh
python3 -I deploy/nas-migration.py --root /opt/stacks --stack production
# 仅在生产变更获批后执行
python3 -I deploy/nas-migration.py --root /opt/stacks --stack production --apply --confirm-production
```

**后续 Compose 操作**请继续用原物理目录和原项目名，默认同时加载基础文件和覆盖文件。显式指定 `-f` 时必须依次包含这两个文件。只指定基础文件会读回旧名称。现有容器的 Compose 配置哈希和原始镜像引用不会随改名更新，未来 `compose up` 可能触发重建，覆盖文件也会遮住基础文件里的镜像更新。下一次发布前先回退命名，或在独立发布窗口把覆盖项纳入正式部署配置。不要用 `up` 验证本次改名。

## 回退与中断恢复

```sh
python3 -I deploy/nas-migration.py --root /opt/stacks --stack acceptance --rollback
python3 -I deploy/nas-migration.py --root /opt/stacks --stack acceptance --rollback --apply

python3 -I deploy/nas-migration.py --root /opt/stacks --stack production --rollback
python3 -I deploy/nas-migration.py --root /opt/stacks --stack production --rollback --apply --confirm-production
```

回退预览与执行都会先检查记录的所有者、权限、完整性、配置摘要、覆盖文件、链接、镜像标签及所有待改服务，包括尚未改名和已恢复原名的容器。即使名称、标签和镜像都相同，替换容器的 ID 也无法通过检查。任一预检不符时不执行写操作。回退只改回仍用新名的原容器，按旧名复查后依次移除链接、覆盖文件，最后删除恢复记录。保留已有的镜像别名和原标签。完成后请按旧名复查健康、日志和挂载。

多步操作无法跨文件系统和 Docker 实现原子提交。每个变更前，工具先将对应进度写为 `null`，表示这一步待确认，完成后再记录实际状态。每次更新都校验上一次记录，通过临时文件、原子替换和同步落盘。执行中断后，先确认没有仍在运行的变更，再运行 `--rollback` 预览。仅待确认的一步允许处于变更前或变更后状态，其他步骤必须与记录一致。即使仅添加了镜像别名、尚未创建链接、部分容器已改名或回退清理中断，也可在预览通过后按上面的命令继续回退。

启动时间变化通常会阻止回退。唯一例外是正向改名后立即复查时，工具确认同一容器和镜像发生重启。工具保留原 `StartedAt`，另记当时观察到的新值并立即停止。确认重启原因和服务健康后，只有与该新值完全一致才可回退。再次重启、回退期间重启或中断导致新值未落盘时均需人工核对。

若记录缺失、损坏、权限不符、只有旧版覆盖文件，或出现其他配置、路径、容器、标签漂移，停止操作并按私有备份逐项核对。不要根据当前容器补造记录、盲删文件或强制重建。

## 离线回归

```sh
python3 -B -m unittest discover -s deploy/tests -p test_nas_migration.py -v
```

测试只使用临时目录和模拟 Docker 命令，不连接守护进程或 NAS。真实 Compose 解析、管理器行为和业务健康仍须在相应环境单独核对。
