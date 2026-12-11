# hw-monitor

A Yoke Plugin that watches the host's load: CPU, memory and pressure as streams, a snapshot, their recent
history, and two alarms.

- Three streams, while each flows: `hw.cpu` — the aggregate usage, and each core's usage and, where the
  kernel has cpufreq, its clock as `frequency_mhz` —, `hw.memory`, and `hw.pressure` — the load average and
  the kernel's pressure figures, saying `"available": false` where the kernel has none.
- The question `hw.snapshot`: the latest of each, without opening a stream.
- The question `hw.history` `{"stream", "series"?, "seconds"?, "points"?}`: a stream's recent history,
  kept in memory, so that a chart opened now is already full.
- Two occurrences: `hw.memory.low` (severity 50) and `hw.cpu.saturated` (severity 30), each once its
  threshold has held long enough, and again only after the figure has come back past it.

Every sample states `schema`, `at_ms` and `sequence`: the count of its stream's readings since the unit
started, whether or not the stream flowed. **An interface that attaches late** subscribes to a stream, then
asks `hw.snapshot`, whose readings carry theirs, and drops what the stream brings at or below them.

## The recent history

**Each stream keeps its recent history in memory, and never on disk**: every reading for the last 15
minutes, then one point a minute holding the mean, the minimum and the maximum, back to
`--history-seconds` (21600, six hours; 0 keeps none). Nothing is written anywhere, and a history starts
again with the unit. The Plugin reads the machine every `--interval-ms` whether or not anyone watches, for
its alarms, so a history costs it memory alone — at the defaults, about 115 KiB.

A history holds **series**, each a number of the stream's frames, named as the frame names it:

| Stream | Series |
| --- | --- |
| `hw.cpu` | `aggregate_usage_percent`; with `--history-cores`, `cores.<n>.usage_percent` for each core |
| `hw.memory` | `usage_percent`, `available_bytes`, `swap_used_bytes` |
| `hw.pressure` | `load.0` (the load over a minute); `cpu.some_avg10`, `cpu.full_avg10`, `memory.some_avg10`, `memory.full_avg10`, `io.some_avg10`, `io.full_avg10` where the kernel has them |

`hw.history` takes `stream` (one of the three), and optionally `series` (the names wanted; all when
absent), `seconds` (the span back from now; all that is kept when absent) and `points` (at most how many
points a series, 2 to 10,000). It answers

    {"schema": 1, "stream": "hw.memory", "sequence": 5400, "since_ms": …, "step_ms": 1000,
     "series": [{"name": "usage_percent", "unit": "%", "points": [{"at_ms": …, "value": 41.2}, …]}, …]}

oldest first. A point that stands for one reading holds `at_ms` and `value`; one that stands for several —
a minute of the older readings, or points folded together — holds their mean as `value`, and `min` and
`max`. Where fewer points are asked than are kept, the span is cut into that many equal lengths of time
and each is folded into one point. One answer holds at most 10,000 points across its series, folded the
same way where more are kept. A reading with no value for a series — a kernel with no pressure figures —
gives no point. `since_ms` is the oldest moment kept, which after a restart is later than the span;
`step_ms` is how often a reading is taken. Values are kept as 32-bit floats.

**An interface that opens a chart** subscribes to the stream, then asks `hw.history`, and drops what the
stream brings at or below the `sequence` the history was answered with: the history and the stream then
join with no reading lost and none twice.

A history the application keeps none of is failed as `unsupported`; a stream the Plugin does not have, or
a series a history does not keep, as `not_found`; a payload it cannot read, as `invalid`.

## Arguments and grants

The application sets among the unit's arguments
`--interval-ms` (1000), `--memory-low-percent` (10), `--cpu-saturated-percent` (95), `--for-seconds` (30),
`--history-seconds` (21600) and the flag `--history-cores`.

Nothing is granted by declaring it: an operator grants each `stream.*.publish`, `query.hw.snapshot.answer`,
`query.hw.history.answer` and each `event.*.report`.


Take it into an application with `yoke-compose add plugin https://github.com/yoke-project/yoke-plugin-hw-monitor@<tag>`.
Build it with `yoke-compose build`, and try it from `try/`.

Licensed under the Apache License 2.0.
