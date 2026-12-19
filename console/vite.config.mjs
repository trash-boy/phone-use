import { defineConfig } from "vite";
import { readFileSync } from "node:fs";
import { createHash } from "node:crypto";

// Only an explicit local build can bundle the reviewed adapter. No URL or
// runtime configuration supplied by a gateway can select device code.
function windowReader(mode) {
  if (mode !== "android-reader") return null;
  const dex = readFileSync(new URL("../target/android-ui/phone-use-windows.dex", import.meta.url));
  if (createHash("sha256").update(dex).digest("hex") !== "7cb9d98749a9f972248758ac37d03649a4dc0f2468cfc7563a85517a878e9343") {
    throw new Error("Unrecognized WindowReader. Rebuild with platforms/android/ui/build.sh and the documented SDK.");
  }
  return dex.toString("base64");
}
export default defineConfig(({ mode }) => ({
  define: { __ANDROID_WINDOW_READER__: JSON.stringify(windowReader(mode)) },
  // Portable assets for both the standalone gateway and viewer /console/.
  base: process.env.WEB_BASE || "./",
  plugins: [
    {
      name: "android-third-party-notices",
      async generateBundle() {
        const { readFile } = await import("node:fs/promises");
        for (const filename of ["LICENSE", "NOTICE", "TANGO-LICENSE"])
          this.emitFile({
            type: "asset",
            fileName:
              filename === "TANGO-LICENSE"
                ? "licenses/tango-MIT.txt"
                : `licenses/scrcpy-${filename}.txt`,
            source: await readFile(
              new URL(`./web/android/vendor/${filename}`, import.meta.url),
              "utf8",
            ),
          });
      },
    },
  ],
  server: {
    port: 5173,
    strictPort: true,
    proxy: {
      "/api": { target: "http://127.0.0.1:8787" },
      "/device": { target: "ws://127.0.0.1:8787", ws: true },
      "/ios": { target: "ws://127.0.0.1:8787", ws: true },
    },
  },
  build: { outDir: "dist", target: "es2022" },
}));
