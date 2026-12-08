# Example: non-idempotent payment retry

`pre/` is a small payments service. `change/` adds `PaymentService.charge()`. The new method calls the gateway before checking `store.get_by_key(request.idempotency_key)`, so a client that retries after a timeout is charged twice.

```bash
examples/make-repo.sh examples/payments-idempotency "$TMPDIR/pay-demo"
cervello --repo "$TMPDIR/pay-demo" review
```

`mock.json` holds scripted reviewer output so the demo and tests run offline. It is not a real model. To try a real model, delete `.cervello/config.toml` in the demo repo and run `cervello --repo … review --provider qwen` against your inference server.

With the default strategy the finding is reported as **SUSPECTED** and nothing is executed. `review --strategy d` runs a generated reproduction test in a disposable Docker container and marks it **VERIFIED** ("gateway calls expected 1, actual 2"). It needs a reachable Docker daemon: local, or remote via an untracked config entry such as

```toml
[verify]
docker_host = "ssh://user@docker-host.local"
```

Without Docker the finding is a **GAP** and no repro tokens are spent.
