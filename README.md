# context-ceiling

**Where does your llama.cpp server actually stop working — and what does each step cost?**

`llama-bench` sweeps depth and reports speed. It does not tell you where the thing *breaks*, what
the failure looks like, or how much VRAM each step really holds. `context-ceiling` starts a real
`llama-server` at each context size, asks it for one completion, and records what it cost and how it
died.

```
$ context-ceiling --bin ./llama-server --model model.gguf \
    --contexts 16384,131072,262144 \
    --extra "-ub 2048 -b 4096 -fa on -ctk q8_0 -ctv q8_0"

  context   VRAM GiB   prompt_n  prefill t/s  decode t/s  result
------------------------------------------------------------------
    16384       33.9       3557       789.0        34.9  ok
   131072       40.1       3557       756.6        38.3  ok
   262144       45.5       3557       180.7        27.6  ok
```

Every number comes from the server's own timings and from `/sys/class/drm/*/device/mem_info_vram_used`.
Nothing is estimated, and a size that fails reports the error text instead of a dash.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/Sophia-Thickums/context-ceiling/main/install.sh | sh
```

Rust, standard library only, no crates. Or build it yourself:

```sh
git clone https://github.com/Sophia-Thickums/context-ceiling
cd context-ceiling && cargo build --release
```

## Options

```
--bin <path>          llama-server binary                         (required)
--model <path>        GGUF model                                  (required)
--mmproj <path>       multimodal projector, if any
--contexts <list>     comma separated -c values   (default 16384,32768,65536,131072)
--extra "<flags>"     extra server flags, quoted   (default none)
--port <n>            port to use                               (default 8099)
--probe-tokens <n>    approximate prompt size                   (default 4000)
--timeout <s>         seconds to wait for the server to start    (default 240)
--json                machine readable output
```

## What it does per step

1. Records VRAM in use across every DRM card.
2. Starts `llama-server` with your flags and that `-c`.
3. Waits for `/health` to answer, or for the process to exit.
4. Sends one completion of roughly `--probe-tokens` and reads the server's own timings.
5. Kills the server, reports the row, moves on.

A server that never comes up reports the last interesting line of its own log, so the failure is
named rather than summarised as "failed".

## Two things this measures that a benchmark will not

**A ceiling can be intermittent.** On one three-card Vulkan pool, `-c 262144` at a ~5,300-token
probe passed on some runs and returned `vk::Queue::submit: ErrorDeviceLost` on others, from an
identical command. A single run would have reported that size as either perfectly fine or
completely broken. Run each size more than once before believing it.

**Memory is not the only limit.** The same pool cannot start at `-c 1048576`, and the reason is not
the KV cache: the graph asks for a 142 GB host buffer before any work happens. A tool that only
adds up weights and cache would have predicted that size would fit.

## Caveats that matter

- **It starts and kills real servers.** Nothing else may be using the port, and a model load takes
  as long as it takes. This is a measurement harness, not something to run on a machine you are
  using.
- **One completion is not a benchmark.** Decode figures come from 32 generated tokens, which is
  enough to catch an order-of-magnitude collapse and not enough to quote as a rate. Use
  `llama-bench` when you want a performance number; use this when you want to know where the wall
  is.
- **VRAM is read from sysfs**, so it is the driver's own accounting and includes everything else
  holding memory on those cards.

MIT.
