// Copyright 2024 the JSR authors. All rights reserved. MIT license.

export const WRANGLER = ["npx", "--yes", "wrangler@4"] as const;

async function descendants(pid: number): Promise<number[]> {
  const { stdout } = await new Deno.Command("pgrep", {
    args: ["-P", String(pid)],
  }).output();
  const children = new TextDecoder().decode(stdout).split("\n")
    .filter((line) => line !== "").map(Number);
  const nested = await Promise.all(children.map(descendants));
  return [...nested.flat(), ...children];
}

// npx does not pass signals on to wrangler and workerd.
export async function killTree(child: Deno.ChildProcess) {
  for (const pid of [...await descendants(child.pid), child.pid]) {
    try {
      Deno.kill(pid, "SIGTERM");
    } catch {
      // already gone
    }
  }
  await child.status;
}
