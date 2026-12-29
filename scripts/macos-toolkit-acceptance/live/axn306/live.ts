// look() then changedSince() through the TypeScript SDK. Usage: live.ts <Calculator's pid>; prints one JSON line.
import { Axon } from "../../../../sdk/ts/src/index.ts";

type Json = Record<string, any>;
const app = (await Axon.connect({ warn: () => {} })).app("Calculator");

const until = async (key: string, since: string | undefined): Promise<Json> => {
  let answer: Json = {};
  for (let i = 0; i < 20; i++) {
    answer = await app.changedSince(since);
    if (key in answer) break;
    await new Promise((done) => setTimeout(done, 250));
  }
  return answer;
};

const look = await app.look({ screenshot: false }) as Json;
const queue: Json[] = look.app.windows.map((window: Json) => window.root);
let name = "";
while (queue.length && !name) {
  const element = queue.pop()!;
  if (element.identifier === "Seven") name = element.name;
  queue.push(...(element.children ?? []));
}

const selector = app.appSelector;
const first = app.lastSince;
const bare = await app.changedSince() as Json; // the call that always threw
const chained = app.lastSince === bare.since && bare.since !== first;
const settled = await until("unchanged", first);
const click = await app.click(name) as Json;
const changed = await until("diff", settled.since);
const ok = selector === process.argv[2] && chained && settled.unchanged === true
  && click.dispatchSuccess === true && "diff" in changed;
console.log(JSON.stringify({
  ok, selector, noArgumentKeys: Object.keys(bare).sort(), chained,
  beforePress: Object.keys(settled).sort(), clickDispatched: click.dispatchSuccess, afterPress: changed,
}));
process.exit(ok ? 0 : 1);
