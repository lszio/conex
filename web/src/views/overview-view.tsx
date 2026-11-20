// 总览（设计增补 §6「总览+详情」）：一屏回答三件事——hub 活着吗、节点和
// 模块在不在、浏览器到节点的直连通不通。数据全部来自既有 bench 状态与一次
// 性 /v1 探针，不新增第二事实源；每块要么真实数据，要么说清缺什么、怎么补。
// 这是默认视图：私有部署的 hub 自身不承载内容，访问后「能不能连上」必须在
// 第一屏可见，而不是藏在某个标签后面。

import { Badge, Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { Button } from "@/components/ui/button";
import { Input, Label } from "@/components/ui/card";
import {
  CONTRACT_AGENT,
  CONTRACT_LLM,
  CONTRACT_METRICS,
  CONTRACT_RELATIONS,
  type Workbench,
} from "@/hooks/use-workbench";

/** 字节读数:保持原始十进制串的数值语义,只加人读的单位。 */
function formatBytes(raw: string): string {
  const value = Number(raw);
  if (!Number.isFinite(value) || value < 0) return `${raw} 字节`;
  if (value < 1024) return `${value} 字节`;
  if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KiB`;
  if (value < 1024 * 1024 * 1024) return `${(value / (1024 * 1024)).toFixed(1)} MiB`;
  return `${(value / (1024 * 1024 * 1024)).toFixed(1)} GiB`;
}

function Stat({ label, value, testId }: { label: string; value: string; testId: string }) {
  return (
    <div className="grid gap-0.5">
      <span className="text-xs text-[var(--color-muted-foreground)]">{label}</span>
      <span data-testid={testId} className="font-mono text-lg font-medium tabular-nums">
        {value}
      </span>
    </div>
  );
}

/** 连接卡(刀12):hub 进程视角的连接统计,单一来源 /private/connections。
 * 在线数与累计数同源;累计计数随 hub 进程重启清零——这不是缺陷而是口径,
 * 卡片必须说出来,否则清零会被当成数字丢失。 */
function ConnectionsCard({ bench }: { bench: Workbench }) {
  const connections = bench.connections;
  return (
    <Card data-testid="connections-card">
      <CardHeader>
        <CardTitle className="text-sm">连接</CardTitle>
      </CardHeader>
      <CardContent className="grid gap-3">
        {bench.connectionsError ? (
          <p role="alert" className="text-xs text-[var(--color-destructive)]">
            连接统计不可达：{bench.connectionsError}（每 10 秒自动重试）
          </p>
        ) : !connections ? (
          <p className="text-xs text-[var(--color-muted-foreground)]">正在读取连接统计…</p>
        ) : (
          <>
            <div className="grid grid-cols-2 gap-x-4 gap-y-3 sm:grid-cols-5">
              <Stat label="在线" value={connections.clientsOnline} testId="conn-clients-online" />
              <Stat
                label="累计接受"
                value={connections.connectionsAcceptedTotal}
                testId="conn-accepted-total"
              />
              <Stat
                label="累计关闭"
                value={connections.connectionsClosedTotal}
                testId="conn-closed-total"
              />
              <Stat
                label="问候往返"
                value={connections.helloRoundTripsTotal}
                testId="conn-hello-total"
              />
              <Stat
                label="共享文件"
                value={`${connections.filesSharedTotal} 个 / ${formatBytes(connections.bytesSharedTotal)}`}
                testId="conn-shared-total"
              />
            </div>
            <p className="text-xs text-[var(--color-muted-foreground)]">
              在线 = hub 上可被寻址的浏览器链路(本工作台每个标签页一条)；累计接受/关闭 =
              hub 进程启动以来完成握手的链路与其中已结束的链路——节点发布链与浏览器链路都计入。
              问候往返与共享文件来自客户端问候/文件场景,没有发生时如实为 0。
              <strong className="font-medium">累计计数随 hub 进程重启清零</strong>
              (进程生命周期口径,无持久化)；在线数读的是 registry,与累计数无关。
            </p>
          </>
        )}
      </CardContent>
    </Card>
  );
}

const CHANNEL_CONTRACTS = [
  [CONTRACT_AGENT, "Agent 会话"],
  [CONTRACT_METRICS, "服务器指标"],
  [CONTRACT_RELATIONS, "关系与标注"],
  [CONTRACT_LLM, "模型服务"],
] as const;

function stateBadge(state: string) {
  if (state === "ready") return <Badge variant="success">直连</Badge>;
  if (state === "reconnecting") return <Badge variant="secondary">重连中</Badge>;
  if (state === "connecting") return <Badge variant="secondary">连接中</Badge>;
  if (state === "closed") return <Badge variant="outline">已关闭</Badge>;
  return <Badge variant="destructive">离线</Badge>;
}

function GatewayRow({ bench }: { bench: Workbench }) {
  const gateway = bench.gateway;
  if (gateway.status === "mounted") {
    return (
      <p className="text-xs text-[var(--color-muted-foreground)]">
        <Badge variant="success">已挂载</Badge>{" "}
        外部 OpenAI 兼容客户端可用 <code className="font-mono">base_url=&lt;hub 地址&gt;/v1</code> + API
        key 调用已获准的模型；key 签发见运行手册 §4。
      </p>
    );
  }
  if (gateway.status === "not-configured") {
    return (
      <p className="text-xs text-[var(--color-muted-foreground)]">
        <Badge variant="outline">未启用</Badge>{" "}
        hub 尚未配置 <code className="font-mono">[llm_gateway]</code>（外部工具暂无法经 hub
        调用模型）；按运行手册 §4 增补 hub 配置并配合节点 [llm] 段后生效。
      </p>
    );
  }
  if (gateway.status === "checking") {
    return (
      <p className="text-xs text-[var(--color-muted-foreground)]">
        <Badge variant="secondary">探测中</Badge> 正在探测 hub 的 /v1 路由…
      </p>
    );
  }
  return (
    <p className="text-xs text-[var(--color-destructive)]">
      <Badge variant="destructive">不可达</Badge> {gateway.detail}
    </p>
  );
}

export function OverviewView({ bench }: { bench: Workbench }) {
  const agentChannel = bench.channelInfo[CONTRACT_AGENT];
  // 节点自报的浏览器直连入口;手填地址与它分叉时给一键采用(局部 const 以便
  // 回调里收窄类型)。
  const advertised = bench.advertisedAddress;

  return (
    <div className="grid gap-4">
      {/* hub 与中继 */}
      <Card>
        <CardHeader>
          <CardTitle className="text-sm">hub 与中继</CardTitle>
        </CardHeader>
        <CardContent className="grid gap-2">
          {bench.directoryError ? (
            <p role="alert" className="text-xs text-[var(--color-destructive)]">
              目录不可达：{bench.directoryError}（每 10 秒自动重试）
            </p>
          ) : (
            <p className="text-xs text-[var(--color-muted-foreground)]">
              目录正常 · {bench.directory?.nodes.length ?? 0} 个已注册节点 · 每 10 秒刷新
            </p>
          )}
          <GatewayRow bench={bench} />
        </CardContent>
      </Card>

      {/* 连接(刀12):hub 进程视角的连接统计 */}
      <ConnectionsCard bench={bench} />

      {/* 节点与模块清单 */}
      {bench.node ? (
        <Card>
          <CardHeader>
            <CardTitle className="text-sm">节点与模块</CardTitle>
          </CardHeader>
          <CardContent className="grid gap-3">
            <p className="font-mono text-xs text-[var(--color-muted-foreground)]">
              {bench.node.principal} · 节点 {bench.node.nodeId.slice(0, 8)} · epoch{" "}
              {bench.node.nodeEpoch.slice(0, 8)} · 注册于{" "}
              {new Date(Number(bench.node.registeredAtMs)).toLocaleString()}
            </p>
            <div className="grid gap-2">
              {bench.node.instances.flatMap((instance) =>
                instance.modules.map((module) => (
                  <div
                    key={`${instance.id}/${module.name}/${module.generation}`}
                    className="flex flex-wrap items-center gap-x-3 gap-y-1 border-b border-[var(--color-border)] pb-1.5 last:border-0"
                  >
                    <span className="text-sm font-medium">{module.name}</span>
                    <span className="font-mono text-xs text-[var(--color-muted-foreground)]">
                      {instance.appId} · 代际 {module.generation}
                    </span>
                    {module.contract?.contractId ? (
                      <Badge variant="outline">{module.contract.contractId}</Badge>
                    ) : (
                      <span className="text-xs text-[var(--color-muted-foreground)]">无契约</span>
                    )}
                    <Badge variant={module.publication === "relay-allowed" ? "success" : "outline"}>
                      {module.publication === "relay-allowed" ? "可中继" : "direct-only"}
                    </Badge>
                    <span className="text-xs text-[var(--color-muted-foreground)]">
                      {module.contract?.methods?.length ?? 0} 个方法
                    </span>
                  </div>
                )),
              )}
            </div>
          </CardContent>
        </Card>
      ) : (
        <Card>
          <CardHeader>
            <CardTitle className="text-sm">节点与模块</CardTitle>
          </CardHeader>
          <CardContent>
            <p className="text-xs text-[var(--color-muted-foreground)]">
              目录中还没有已注册节点。在节点机器上运行 <code className="font-mono">conex-agent
              --node-config node.toml</code>（本机即{" "}
              <code className="font-mono">~/.conex/home-node/start.sh</code>）——节点主动 WSS
              出站连上 hub 后，这里会出现它的身份与模块清单。
            </p>
          </CardContent>
        </Card>
      )}

      {/* 浏览器直连通道 */}
      <Card>
        <CardHeader>
          <CardTitle className="text-sm">浏览器直连</CardTitle>
        </CardHeader>
        <CardContent className="grid gap-3">
          <div className="flex flex-wrap items-end gap-3">
            <Label className="grid gap-1.5">
              <span className="text-xs text-[var(--color-muted-foreground)]">节点地址</span>
              <Input
                value={bench.address}
                onChange={(event) => bench.updateAddress(event.target.value)}
                spellCheck={false}
                className="w-72 font-mono text-xs"
              />
            </Label>
            <Button size="sm" onClick={() => void bench.testConnection()} disabled={bench.testing}>
              {bench.testing ? "测试中…" : "测试连接"}
            </Button>
            {agentChannel ? stateBadge(agentChannel.state) : null}
          </div>
          {agentChannel?.detail ? (
            <p className="font-mono text-xs break-all text-[var(--color-muted-foreground)]">
              {agentChannel.detail}
            </p>
          ) : null}
          {advertised && bench.address !== advertised ? (
            <p className="flex flex-wrap items-center gap-2 text-xs text-[var(--color-muted-foreground)]">
              <span>
                节点自报直连入口 <code className="font-mono">{advertised}</code>
                （当前手填的是别的地址）
              </span>
              <Button
                size="sm"
                variant="outline"
                onClick={() => bench.updateAddress(advertised)}
              >
                采用自报地址
              </Button>
            </p>
          ) : null}
          <div className="flex flex-wrap gap-x-4 gap-y-1">
            {CHANNEL_CONTRACTS.map(([contract, label]) => {
              const info = bench.channelInfo[contract];
              return (
                <span
                  key={contract}
                  data-testid={`channel-${contract}`}
                  className="flex items-center gap-1.5 text-xs"
                >
                  <span className="text-[var(--color-muted-foreground)]">{label}</span>
                  {info ? stateBadge(info.state) : <span>未建立</span>}
                </span>
              );
            })}
          </div>
          <p className="text-xs text-[var(--color-muted-foreground)]">
            地址默认跟随节点自报的直连入口，手填值覆盖自报并按节点记忆；同机浏览器也可用{" "}
            <code className="font-mono">http://127.0.0.1:7451</code>
            （节点多地址监听）。直连不通时浏览器会话与授权不受影响，仅本页数据不可达。
          </p>
        </CardContent>
      </Card>

      {/* 接下来 */}
      <Card>
        <CardHeader>
          <CardTitle className="text-sm">接下来</CardTitle>
        </CardHeader>
        <CardContent className="text-xs text-[var(--color-muted-foreground)]">
          {!bench.node ? (
            <p>启动节点并让它连上 hub；注册成功后本卡自动消失。</p>
          ) : !agentChannel || agentChannel.state !== "ready" ? (
            <p>
              节点已注册但直连未就绪：核对节点地址、确认节点在跑（{" "}
              <code className="font-mono">~/.conex/home-node/start.sh</code>
              ），然后点「测试连接」看完整失败原因。
            </p>
          ) : (
            <p>
              直连就绪。到「会话」选端点与 Workspace 开始对话；要让外部工具经 hub
              调用家里模型，需节点 [llm] 配置 omniroute 上游（运行手册 §4）。
            </p>
          )}
        </CardContent>
      </Card>
    </div>
  );
}
