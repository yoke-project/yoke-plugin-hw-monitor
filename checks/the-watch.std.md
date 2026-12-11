# The watch

| | |
| --- | --- |
| **Feature** | this Plugin against what Yoke last published |
| **Planning item** | yoke-project/yoke-plugin-hw-monitor#1 |

## yoke-plugin-hw-monitor:the-watch.01 — built and taken by the newest release of Yoke, the Plugin runs under its Core and answers

| Field | Value |
| --- | --- |
| **Cites** | specs/95.40 |
| **Level** | L3 |
| **Method** | check |
| **Not applicable in** | — |
| **Label** | blocking |
| **Precondition** | the newest published programs of Yoke |
| **Action** | build the Plugin, take it into `try/`, run it, and ask of it what `ci/probe.sh` asks |
| **Expected** | the instance comes up and the Plugin does what is asked |

## yoke-plugin-hw-monitor:the-watch.02 — the Plugin answers a stream's recent history, joined to the stream by its sequence

| Field | Value |
| --- | --- |
| **Cites** | specs/95.40 |
| **Level** | L3 |
| **Method** | check |
| **Not applicable in** | — |
| **Label** | blocking |
| **Precondition** | the newest published programs of Yoke; the Plugin as `.01` took it, with its arguments by default |
| **Action** | grant `hw.history`, restart the unit, let it read for a few seconds, and ask the history of `hw.memory` |
| **Expected** | the answer states a sequence above zero, the step the unit reads at, and the series `usage_percent`, `available_bytes` and `swap_used_bytes`, each holding the readings taken since the restart |
