#!/usr/bin/env node
import { spawn } from "node:child_process";
import { resolveBinary } from "./binary.js";

try {
  const child = spawn(resolveBinary(), process.argv.slice(2), {
    stdio: "inherit",
  });
  for (const signal of ["SIGINT", "SIGTERM"] as const)
    process.on(signal, () => child.kill(signal));
  child.on("error", (error) => {
    console.error(error.message);
    process.exitCode = 4;
  });
  child.on("close", (code, signal) => {
    process.exitCode = code ?? (signal === "SIGINT" ? 130 : 143);
  });
} catch (error) {
  console.error(error instanceof Error ? error.message : error);
  process.exitCode = 4;
}
