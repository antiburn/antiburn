import assert from "node:assert/strict"
import { test } from "node:test"
import { prepareCliDev } from "./cli-dev.mjs"

for (const host of [
  "aarch64-apple-darwin",
  "x86_64-pc-windows-msvc",
  "aarch64-unknown-linux-gnu",
]) {
  test(`explicit CLI setup maps the host payload: ${host}`, () => {
    const input = ["dev", "--with-cli", "--config", "src-tauri/tauri.debug.conf.json"]
    const output = prepareCliDev(input, {
      readHost: () => `host: ${host}\n`,
    })
    assert.deepEqual(output, [
      "dev",
      "--config",
      "src-tauri/tauri.debug.conf.json",
      "--config",
      "src-tauri/tauri.sidecar.conf.json",
    ])
    assert.ok(input.includes("--with-cli"))
  })
}

test("manual launch without CLI preparation does not read the host", () => {
  const args = ["dev", "--config", "src-tauri/tauri.debug.conf.json"]
  const fail = () => {
    throw new Error("unexpected preparation")
  }
  assert.equal(prepareCliDev(args, { readHost: fail }), args)
})

test("CLI preparation preserves feature and target options for Cargo", () => {
  const input = [
    "dev",
    "--with-cli",
    "--features",
    "cloud",
    "--features=analytics",
    "--target",
    "aarch64-apple-darwin",
    "--config",
    "src-tauri/tauri.debug.conf.json",
  ]
  assert.deepEqual(
    prepareCliDev(input, {
      readHost: () => "host: aarch64-apple-darwin",
    }),
    [
      ...input.filter((argument) => argument !== "--with-cli"),
      "--config",
      "src-tauri/tauri.sidecar.conf.json",
    ],
  )
})

test("debug and release host bundles map the payload", () => {
  for (const flags of [[], ["--debug"], ["-d"], ["--features", "cloud"]]) {
    assert.deepEqual(
      prepareCliDev(["build", ...flags, "--with-cli"], {
        readHost: () => "host: aarch64-apple-darwin",
      }),
      ["build", ...flags, "--config", "src-tauri/tauri.sidecar.conf.json"],
    )
  }
})

test("Windows and Linux manual builds must skip bundling before staging the CLI", () => {
  for (const host of ["x86_64-pc-windows-msvc", "aarch64-unknown-linux-gnu"]) {
    const readHost = () => `host: ${host}\n`
    for (const suffix of [
      [],
      ["--bundles", host.includes("linux") ? "appimage" : "nsis"],
      ["--", "--no-bundle"],
    ]) {
      assert.throws(
        () =>
          prepareCliDev(["build", "--with-cli", ...suffix], {
            readHost,
            createConfig: () => assert.fail("must reject before staging"),
          }),
        /Manual CLI bundles on Windows and Linux are unsupported/,
      )
    }
    assert.deepEqual(prepareCliDev(["build", "--with-cli", "--no-bundle"], { readHost }), [
      "build",
      "--no-bundle",
      "--config",
      "src-tauri/tauri.sidecar.conf.json",
    ])
  }
})

test("unsupported and cross-target development requests fail before building", () => {
  for (const args of [
    ["dev", "--with-cli", "--target=x86_64-pc-windows-msvc"],
    ["info", "--with-cli"],
  ]) {
    assert.throws(() =>
      prepareCliDev(args, {
        readHost: () => "host: aarch64-apple-darwin",
      }),
    )
  }
  assert.throws(
    () =>
      prepareCliDev(["dev", "--with-cli"], {
        readHost: () => "host: unsupported",
      }),
    /Unsupported/,
  )
})

test("missing or empty target values fail before building", () => {
  for (const suffix of [["--target"], ["--target="], ["--target", "--config", "debug.json"]]) {
    assert.throws(
      () =>
        prepareCliDev(["dev", "--with-cli", ...suffix], {
          readHost: () => "host: aarch64-apple-darwin",
        }),
      /requires a value/,
    )
  }
})

test("sidecar options precede the runner separator and preserve all forwarded arguments", () => {
  const forwarded = ["--", "--", "--verbose", "--target", "other-target", "--with-cli"]
  const args = ["dev", "--with-cli", ...forwarded]
  assert.deepEqual(
    prepareCliDev(args, {
      readHost: () => "host: aarch64-apple-darwin",
    }),
    ["dev", "--config", "src-tauri/tauri.sidecar.conf.json", ...forwarded],
  )
})

test("forwarded preparation flags do not select the CLI", () => {
  const args = ["dev", "--", "--with-cli", "--target=other-target"]
  const fail = () => assert.fail("forwarded flags must not prepare a payload")
  assert.equal(prepareCliDev(args, { readHost: fail }), args)
})
