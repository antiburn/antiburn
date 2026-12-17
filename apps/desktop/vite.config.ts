import { fileURLToPath, URL } from "node:url"
import type { ViteDevServer } from "vite"

import tailwindcss from "@tailwindcss/vite"
import babel from "@rolldown/plugin-babel"
import react, { reactCompilerPreset } from "@vitejs/plugin-react"
// `vitest/config` re-exports Vite's `defineConfig` with the `test` block typed.
import { defineConfig } from "vitest/config"
import { promotionCatalogPlugin } from "./scripts/promotionCatalog"

/** Port the Tauri shell expects for the dev server (see `tauri.conf.json`). */
const DEV_SERVER_PORT = 1420

// Keep new suites in jsdom until they run without browser globals or React cleanup.
const nodeTests = [
  "tests/*.{test,spec}.ts",
  "src/components/{activity/activityFeedGrouping,session/tokensCard}.test.ts",
  "src/lib/{activityEntries,agent*,anchoredTrigger,appSearch.types,brandMarks}.test.ts",
  "src/lib/{checkAvailability,cloud,externalStore,hud*,ledPeriod,popoverHeight}.test.ts",
  "src/lib/{navigation/mainViews,promotions/PromotionSession,rendererHealth,scopedSweep}.test.ts",
  "src/lib/{sessionIpc,settings*,smartCheckProviders,tauriEvents,tokenMap,usageBars,viewTransition}.test.ts",
  "src/lib/presentation/!(checkReport|checkRows|sessionDiscussionPrompt).test.ts",
  "src/onboarding/folderSyncDraft.test.ts",
  "src/views/main-window/{overview/agentsProgress,WindowChromeSession}.test.ts",
  "src/views/main-window/quota/{quotaLayout,quotaPaths,quotaSeries}.test.ts",
  "src/views/settings/ProviderSettingsSession.test.ts",
]

export default defineConfig(async ({ command, mode }) => {
  const developmentDirectory =
    mode === "test"
      ? await import("./tests/promotionFixture").then(({ createPromotionFixture }) =>
          createPromotionFixture(),
        )
      : undefined
  return {
    // The visual server aliases Tauri imports. Its optimizer cache cannot serve the real webviews.
    cacheDir: "node_modules/.vite-desktop",
    plugins: [
      promotionCatalogPlugin(
        command,
        mode,
        developmentDirectory ? { developmentDirectory } : {},
      ),
      {
        name: "tauri-webview-module-cache",
        configureServer(server: ViteDevServer) {
          server.middlewares.use((request, _response, next) => {
            // A new Tauri webview can lack the cached body for a conditional Vite response. Send every module body.
            delete request.headers["if-none-match"]
            delete request.headers["if-modified-since"]
            next()
          })
        },
      },
      react(),
      babel({ presets: [reactCompilerPreset()] }),
      tailwindcss(),
    ],

    // Tauri reads the shell's stderr, so Vite must not clear it, and the dev
    // server has to stay on the exact port `devUrl` points at.
    clearScreen: false,
    server: {
      host: "127.0.0.1",
      port: DEV_SERVER_PORT,
      strictPort: true,
      // Do not store a partial module graph for a later webview.
      headers: { "Cache-Control": "no-store" },
      // The shell's build directory holds no renderer source. On Windows the
      // watcher also fails with EBUSY on the DLLs cargo keeps locked while it
      // compiles, which stops the dev server and with it `tauri dev`.
      watch: { ignored: ["**/src-tauri/**"] },
    },

    // Only variables with these prefixes reach the renderer.
    envPrefix: ["VITE_", "TAURI_ENV_"],

    build: {
      rollupOptions: {
        input: {
          main: fileURLToPath(new URL("./index.html", import.meta.url)),
          mainWindow: fileURLToPath(new URL("./main.html", import.meta.url)),
          nativePeek: fileURLToPath(new URL("./native-peek.html", import.meta.url)),
          onboarding: fileURLToPath(new URL("./onboarding.html", import.meta.url)),
          settings: fileURLToPath(new URL("./settings.html", import.meta.url)),
        },
      },
      // The shell is the only consumer, so target the bundled webviews rather
      // than the browser matrix Vite defaults to.
      target: process.env.TAURI_ENV_PLATFORM === "windows" ? "chrome110" : "safari15",
      // Source maps are useful for Vite's dev server and Tauri debug bundles,
      // but shipping them alongside every embedded webview multiplies the
      // frontend payload without helping an installed reader. Tauri exposes
      // `TAURI_ENV_DEBUG` to its build hook; the mode check keeps direct
      // `vite --mode development` builds equally debuggable.
      sourcemap:
        command === "serve" || mode !== "production" || process.env.TAURI_ENV_DEBUG === "true",
      emptyOutDir: true,
    },

    test: {
      // The label helpers format wall-clock times. Keep their output equal on all CI hosts.
      env: { TZ: "UTC" },
      projects: [
        {
          extends: true,
          test: {
            name: "node",
            environment: "node",
            include: nodeTests,
          },
        },
        {
          extends: true,
          test: {
            name: "dom",
            environment: "jsdom",
            setupFiles: ["./src/test/setup.ts"],
            include: ["src/**/*.{test,spec}.{ts,tsx}", "tests/**/*.{test,spec}.ts"],
            exclude: ["tests/visual/**", ...nodeTests],
          },
        },
      ],
    },
  }
})
