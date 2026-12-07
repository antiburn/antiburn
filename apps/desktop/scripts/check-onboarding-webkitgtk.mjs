/* global print, printerr, window */
import Gio from "gi://Gio"
import GLib from "gi://GLib"
import Gtk from "gi://Gtk?version=3.0"
import Soup from "gi://Soup?version=3.0"
import WebKit2 from "gi://WebKit2?version=4.1"
import System from "system"

const origin = "tauri://localhost"
const documents = new Map([
  [
    "/onboarding.html",
    '<!doctype html><iframe sandbox="allow-scripts" src="/onboarding-demo/index.html?bars=4&island=collapsed"></iframe>',
  ],
  ["/popover.html", "<!doctype html><title>Prewarmed popover</title>"],
])

/** WebKit injects this function into each frame before the page scripts run. */
function installProbe() {
  const { document, parent } = window
  const report = (value) =>
    window.webkit.messageHandlers.probe.postMessage(JSON.stringify(value))
  window.addEventListener("error", (event) => report({ kind: "error", message: event.message }))
  window.addEventListener("unhandledrejection", () =>
    report({ kind: "error", message: "Unhandled rejection" }),
  )
  window.addEventListener("securitypolicyviolation", (event) =>
    report({ kind: "error", message: event.violatedDirective }),
  )

  if (window === window.top) {
    const frame = () => document.querySelector("iframe")?.contentWindow
    let state
    window.setProbeState = (value) => {
      state = value
      frame()?.postMessage({ source: "antiburn-onboarding", state }, "*")
    }
    window.addEventListener("message", (event) => {
      if (event.source === frame() && event.data?.source === "antiburn-onboarding-demo")
        report({ kind: "demo", type: event.data.type })
    })
    window.addEventListener(
      "load",
      () => {
        if (state) window.setProbeState(state)
      },
      true,
    )
    return
  }

  if (window.location.pathname !== "/onboarding-demo/index.html") return
  window.addEventListener("message", (event) => {
    if (event.source !== parent || event.data?.source !== "antiburn-onboarding") return
    window.requestAnimationFrame(() =>
      window.requestAnimationFrame(() => {
        const root = document.getElementById("root")
        let parentBlocked = false
        try {
          void parent.document
        } catch {
          parentBlocked = true
        }
        report({
          kind: "render",
          sequence: event.data.state.sequence,
          visible: event.data.state.visible,
          limits: Boolean(root?.querySelector(".limits-scene")),
          children: root?.childElementCount ?? 0,
          parentBlocked,
        })
      }),
    )
  })
}

/** Both windows use the same scheme handler and the app's policy for every HTML response. */
function serveResource(request, assets, policy) {
  const path = request.get_path()
  let body
  let mime = "text/html"
  if (documents.has(path)) {
    body = new GLib.Bytes(new TextEncoder().encode(documents.get(path)))
  } else if (path.startsWith("/onboarding-demo/")) {
    const name = GLib.path_get_basename(path)
    const file = assets.get_child(name)
    if (file.query_file_type(Gio.FileQueryInfoFlags.NONE, null) !== Gio.FileType.REGULAR)
      throw new Error(`Missing bundled asset: ${name}`)
    body = file.load_bytes(null)[0]
    const [contentType] = Gio.content_type_guess(name, null)
    mime = Gio.content_type_get_mime_type(contentType)
  } else {
    throw new Error(`Unexpected resource: ${path}`)
  }

  const stream = Gio.MemoryInputStream.new_from_bytes(body)
  const response = WebKit2.URISchemeResponse.new(stream, body.get_size())
  response.set_content_type(mime)
  const headers = Soup.MessageHeaders.new(Soup.MessageHeadersType.RESPONSE)
  headers.append("Access-Control-Allow-Origin", origin)
  if (mime === "text/html") headers.append("Content-Security-Policy", policy)
  response.set_http_headers(headers)
  request.finish_with_response(response)
}

/** Advance only after the demo reports readiness and the sandboxed frame renders the state. */
function createOnboardingView(context, finish) {
  const manager = WebKit2.UserContentManager.new()
  const view = new WebKit2.WebView({ web_context: context, user_content_manager: manager })
  view.get_settings().set_enable_write_console_messages_to_stdout(true)
  const visibility = [true, false, true]
  let sequence = 0
  let ready = false

  function sendState() {
    const state = {
      sequence,
      visible: visibility[sequence],
      slide: 1,
      theme: "dark",
      platform: "unsupported",
      step: 0,
      elapsed: 0,
      transferProgress: 0,
      paused: false,
    }
    view.evaluate_javascript(
      `window.setProbeState(${JSON.stringify(state)})`,
      -1,
      null,
      null,
      null,
      null,
    )
    return GLib.SOURCE_REMOVE
  }

  manager.connect("script-message-received::probe", (_manager, result) => {
    if (sequence === visibility.length) return
    const message = JSON.parse(result.get_js_value().to_string())
    if (message.kind === "error") return finish(false, message.message)
    if (message.kind === "demo") {
      if (message.type === "error") return finish(false, "The demo reported a runtime error")
      if (message.type === "ready") ready = true
      return
    }
    if (message.kind !== "render" || !ready || message.sequence !== sequence) return
    if (
      Boolean(message.children) !== visibility[sequence] ||
      message.limits !== visibility[sequence] ||
      !message.parentBlocked
    )
      return finish(false, `Unexpected render or isolation state: ${JSON.stringify(message)}`)

    sequence++
    if (sequence === visibility.length) finish(true, "Limits loads, hides, and resumes")
    else GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, sendState)
  })
  manager.register_script_message_handler("probe")
  manager.add_script(
    WebKit2.UserScript.new(
      `(${installProbe.toString()})();`,
      WebKit2.UserContentInjectedFrames.ALL_FRAMES,
      WebKit2.UserScriptInjectionTime.START,
      null,
      null,
    ),
  )
  view.connect("load-changed", (_view, event) => {
    if (event === WebKit2.LoadEvent.FINISHED) sendState()
  })
  return view
}

/** Create both windows in the given order and discard their shared context after the check. */
function runOrder(names, assets, policy) {
  const loop = GLib.MainLoop.new(null, false)
  let passed
  function finish(success, message) {
    if (passed !== undefined) return
    passed = success
    print(`${success ? "PASS" : "FAIL"} [${names[0]} first]: ${message}`)
    loop.quit()
  }

  const context = WebKit2.WebContext.new_ephemeral()
  context.get_security_manager().register_uri_scheme_as_secure("tauri")
  context.register_uri_scheme("tauri", (request) => {
    try {
      serveResource(request, assets, policy)
    } catch (error) {
      request.finish_error(
        new GLib.Error(Gio.io_error_quark(), Gio.IOErrorEnum.FAILED, error.message),
      )
      finish(false, error.message)
    }
  })
  const windows = names.map((name) => {
    const view =
      name === "onboarding"
        ? createOnboardingView(context, finish)
        : new WebKit2.WebView({ web_context: context })
    const window = new Gtk.Window({ default_width: 860, default_height: 620 })
    window.add(view)
    window.show_all()
    view.load_uri(`${origin}/${name}.html`)
    return window
  })
  let timeout = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 20, () => {
    timeout = 0
    finish(false, "Startup or render timed out")
    return GLib.SOURCE_REMOVE
  })
  if (passed === undefined) loop.run()
  if (timeout) GLib.Source.remove(timeout)
  for (const window of windows) window.destroy()
  return passed
}

const usage = "Usage: gjs -m check-onboarding-webkitgtk.mjs [--assets DIR] [--config FILE]"

function usageError(message) {
  printerr(`${usage}\n${message}`)
  return 2
}

function main(args) {
  const desktop = Gio.File.new_for_uri(import.meta.url)
    .get_parent()
    .get_parent()
  const files = {
    assets: desktop.resolve_relative_path("dist/onboarding-demo"),
    config: desktop.resolve_relative_path("src-tauri/tauri.conf.json"),
  }
  for (let i = 0; i < args.length; i++) {
    const arg = args[i]
    if (arg === "--help" || arg === "-h") {
      print(
        `${usage}\nCheck bundled onboarding examples with Linux WebKitGTK and the shared app CSP.`,
      )
      return 0
    }
    const option = /^--(assets|config)(?:=(.*))?$/.exec(arg)
    if (!option) return usageError(`Unknown argument: ${arg}`)
    const path = option[2] ?? args[++i]
    if (path === undefined || (option[2] === undefined && path.startsWith("-")))
      return usageError(`Expected a path after ${arg}`)
    files[option[1]] = Gio.File.new_for_path(path)
  }
  const [, bytes] = files.config.load_contents(null)
  const policy = JSON.parse(new TextDecoder().decode(bytes)).app.security.csp
  if (typeof policy !== "string") throw new Error("Expected a CSP string at app.security.csp")
  if (
    files.assets.get_child("index.html").query_file_type(Gio.FileQueryInfoFlags.NONE, null) !==
    Gio.FileType.REGULAR
  )
    return usageError("Build the desktop frontend before running this check")

  Gtk.init(null)
  print(
    `WebKitGTK ${WebKit2.get_major_version()}.${WebKit2.get_minor_version()}.${WebKit2.get_micro_version()}`,
  )
  for (const names of [
    ["popover", "onboarding"],
    ["onboarding", "popover"],
  ]) {
    if (!runOrder(names, files.assets, policy)) return 1
  }
  return 0
}

let status = 1
try {
  status = main(System.programArgs)
} catch (error) {
  printerr(error.message)
}
System.exit(status)
