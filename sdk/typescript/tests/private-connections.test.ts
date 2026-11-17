//! 刀12 连接统计投影:PrivateHubClient.connections() 与 client/status 生成
//! 面的契约缺口钉子。全部针对脚本化假 fetch,无网络。

import { expect, test } from "bun:test";

import { PrivateHubClient, type ConnectionStatsSnapshot } from "../src/private";
import { ClientStatusResponse, GroupStatus } from "../src/generated/conex/dashboard";

const SNAPSHOT = {
  clientsOnline: "2",
  connectionsAcceptedTotal: "31",
  connectionsClosedTotal: "29",
  helloRoundTripsTotal: "4",
  filesSharedTotal: "7",
  bytesSharedTotal: "246509",
  sampledAtMs: "1763470000000",
};

function privateClient(
  handler: (url: string, init?: RequestInit) => Response,
): { client: PrivateHubClient; urls: string[] } {
  const urls: string[] = [];
  const client = new PrivateHubClient("", async (url, init) => {
    urls.push(String(url));
    return handler(String(url), init);
  });
  return { client, urls };
}

test("connections() reads the private route with the session cookie", async () => {
  const { client, urls } = privateClient(() =>
    new Response(JSON.stringify(SNAPSHOT), { status: 200 }),
  );
  const snapshot: ConnectionStatsSnapshot = await client.connections();
  expect(urls).toEqual(["/private/connections"]);
  expect(snapshot).toEqual(SNAPSHOT);
  // 计数器按字符串穿过 SDK,不做任何数字化改写。
  expect(typeof snapshot.connectionsAcceptedTotal).toBe("string");
  expect(snapshot.connectionsAcceptedTotal).toBe("31");
  expect(snapshot.bytesSharedTotal).toBe("246509");
});

test("connections() surfaces auth and shape errors as thrown ConexErrors", async () => {
  const unauthorized = privateClient(() => new Response("no session", { status: 401 }));
  let cause: unknown;
  try {
    await unauthorized.client.connections();
  } catch (error) {
    cause = error;
  }
  expect(String(cause)).toContain("401");
  expect((cause as { status?: number }).status).toBe(401);

  const malformed = privateClient(
    () =>
      new Response(JSON.stringify({ ...SNAPSHOT, helloRoundTripsTotal: 4 }), {
        status: 200,
      }),
  );
  await expect(malformed.client.connections()).rejects.toThrow(/malformed/);
});

test("client/status generated face vs broker wire: uint32 counters typing gap", () => {
  // 已知契约缺口(刀12 记录,候选刀13):broker 的 JSON-RPC 面把全部 counter
  // 十进制字符串化(broker.rs 刻意为之)。生成面只有一半对齐:
  // - uint64 字段(sharedBytes 等)生成类型就是 string,wire 直传无损;
  // - uint32 字段(clientsOnline/groupsOnline/roundTrips/filesShared)生成
  //   类型是 number,而 wire 是字符串——fromJSON 以 Number 化容忍,在 uint32
  //   量程内无损,但类型声明与真实 wire 不符。
  // 正解只能落在契约面(proto 口径统一),不是手改生成文件——手改会被
  // generate --check 判漂移,本仓库以生成器字节一致为门禁。
  const status = ClientStatusResponse.fromJSON({
    clientsOnline: "2",
    groupsOnline: "1",
  });
  expect(status.clientsOnline).toBe(2);
  expect(status.groupsOnline).toBe(1);

  const group = GroupStatus.fromJSON({
    groupKey: "k",
    label: "",
    clientsOnline: "2",
    roundTrips: "4",
    filesShared: "1",
    sharedBytes: "18446744073709551615",
  });
  expect(group.clientsOnline).toBe(2);
  expect(group.roundTrips).toBe(4);
  expect(group.filesShared).toBe(1);
  // uint64 生成面是 string:wire 十进制字符串逐字保留,无 Number 化损耗。
  expect(group.sharedBytes).toBe("18446744073709551615");
});
