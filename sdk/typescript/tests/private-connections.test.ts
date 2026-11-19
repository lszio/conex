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

test("client/status counters follow proto JSON canon on the wire (刀13)", () => {
  // 刀13 口径落地:计数器的 JSON 编码遵循 proto JSON 规范——uint32 计数
  // (clientsOnline/groupsOnline/roundTrips/filesShared)是 JSON 数字,与生成
  // 类型(number)一致;uint64(时间戳/sharedBytes/五个累计)是十进制字符串,
  // 与生成类型(string)一致。刀12 记录的类型口径差就此闭合。
  const status = ClientStatusResponse.fromJSON({
    clientsOnline: 2,
    groupsOnline: 1,
    connectionsAcceptedTotal: "31",
    connectionsClosedTotal: "29",
  });
  expect(status.clientsOnline).toBe(2);
  expect(status.groupsOnline).toBe(1);
  // uint64 累计:proto 声明后生成面(string)与 wire 直传一致。
  expect(status.connectionsAcceptedTotal).toBe("31");
  expect(status.connectionsClosedTotal).toBe("29");

  const group = GroupStatus.fromJSON({
    groupKey: "k",
    label: "",
    clientsOnline: 2,
    roundTrips: 4,
    filesShared: 1,
    sharedBytes: "18446744073709551615",
  });
  expect(group.clientsOnline).toBe(2);
  expect(group.roundTrips).toBe(4);
  expect(group.filesShared).toBe(1);
  // uint64 生成面是 string:wire 十进制字符串逐字保留,无 Number 化损耗。
  expect(group.sharedBytes).toBe("18446744073709551615");
});
