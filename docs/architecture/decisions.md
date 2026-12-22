# Adaptive ranking with Gemini

The Decisions API ranks candidates for numbered screenshot marks. The driver supplies the eligible controls, the provider picks IDs, and the driver draws the marks and binds them to the original controls. The model has no control over permissions, actions, geometry or target references. Deterministic ranking remains the default.

## Scope and data sharing

Only the development driver's synthetic bar and Audio fixtures support remote ranking. The ordinary broker service keeps its Unix-only network restriction and zero live grants. A separate foreground broker process handles one driver connection. Its only network destination is Google's [Gemini generateContent endpoint](https://ai.google.dev/api/generate-content).

**Before opting in**, consider what the provider receives. The request includes the optional intent, frame and semantic revisions, image dimensions, mark budget, and candidate metadata such as numeric IDs, names, roles, states, actions and bounds. Keep secrets out of the intent. API calls may cost money. The key stays in the foreground broker's environment when you follow the example below.

Pixel sharing defaults to off. Both `send_crop = true` in the broker configuration and `"send_crop":true` in the individual annotation request are required to send pixels. In that case the driver masks areas outside the eligible control bounds in the requested preview. Visible material inside those bounds may still be shared. The image is sent before marks are drawn.

## Configuration

Build matching binaries in the same directory. The processes check each other's executable identity and user ID.

```sh
mise exec -- cargo build -p kylver-broker -p kylver-dev-driver
target/debug/kylver-broker --check-decisions
```

By default the broker reads `$XDG_CONFIG_HOME/kylver/decisions.toml` or `$HOME/.config/kylver/decisions.toml`. Start from the [example TOML](decisions.example.toml). Use `--decisions-config PATH` after the command options to select a different file. A missing default file leaves the feature disabled.

| Setting | Effect |
| --- | --- |
| `enabled` | Set to `true` to allow an explicit broker launch. Configuration alone sends nothing. |
| `provider` | `gemini` is the supported provider. |
| `model` | Defaults to [Gemini 3.5 Flash-Lite](https://ai.google.dev/gemini-api/docs/models/gemini-3.5-flash-lite). Use a model ID that supports structured JSON and, if requested, image input. |
| `api_key_env` | Name of the environment variable containing the [API key](https://ai.google.dev/gemini-api/docs/api-key). The default is `GEMINI_API_KEY`. Keep the key itself out of TOML and command arguments. |
| `timeout_ms` | Per-request timeout from 100 to 8000 ms. Defaults to 5000. |
| `max_requests` | Per-connection request budget from 1 to 128. Defaults to 16. |
| `send_crop` | Allow the provider to receive an explicitly requested masked fixture preview. Defaults to `false`. |

`--check-decisions` reports `disabled`, `ready`, `invalid_config` or `key_unavailable`. It performs a local configuration check. A ready result leaves key validity, quota, model availability and network access untested.

## Try an adaptive screenshot

After enabling your configuration, run this example from the checkout in Bash. It reads the key without echoing it and passes it only to the foreground broker. The example uses the default key variable. Closing the driver connection ends the broker session.

```bash
(
  set +x
  set -eu
  unset broker key GEMINI_API_KEY
  dir=$(mktemp -d)
  cleanup() {
    if [[ -n ${broker:-} ]]; then
      kill "$broker" 2>/dev/null || true
      wait "$broker" 2>/dev/null || true
    fi
    rm -f "$dir/decisions.sock"
    rmdir "$dir"
  }
  trap cleanup EXIT
  read -rsp 'Gemini API key: ' key
  printf '\n'
  GEMINI_API_KEY="$key" target/debug/kylver-broker --check-decisions
  GEMINI_API_KEY="$key" target/debug/kylver-broker \
    --decisions-socket "$dir/decisions.sock" --allow-remote-decisions &
  broker=$!
  unset key
  while [[ ! -S "$dir/decisions.sock" ]]; do
    kill -0 "$broker" 2>/dev/null || exit 1
    sleep 0.05
  done
  target/debug/kylver-dev-driver --stdio --decisions-socket "$dir/decisions.sock" <<'JSONL'
{"id":1,"op":"hello","version":1,"request":["inspect","capture","remote_decisions_api"]}
{"id":2,"op":"ui.screenshot","surface":"bar","annotate":{"mode":"accessibility","strategy":"adaptive","intent":"Find the audio controls","max_marks":3}}
JSONL
)
```

Check `control_map.strategy` on the reply. A deterministic fallback includes `fallback_reason`. Try the same requests without `--decisions-socket` for a local comparison. For interactive marks, request the relevant action grants separately. A model suggestion is tagged `source: "model"` and kept separate from the observed name.

## Failure and recovery

The broker accepts one client through a private socket in an absolute, user-owned directory with mode `0700`. The socket is removed on connection. The broker waits up to 120 seconds for a connection and limits the session to 120 seconds. Start a fresh broker and driver after expiry or budget exhaustion.

The driver falls back to local ordering if authorization, provider availability or result validation fails. Both sides reject unknown IDs, duplicates, excess marks and injected actions or coordinates. The model cannot replace an existing reference. Dry runs do not contact the provider. The driver never switches to a live desktop on failure.


## Verify without a key

Run `mise run test -- -- decisions gemini adaptive` from the checkout. The tests use local HTTP responses and a private mock driver connection to check the request format, crop handling, binding of reordered marks, budget enforcement, timeouts and rejection of malformed results. No external account is needed.
