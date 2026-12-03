# System logging

Bruk writes structured diagnostics to macOS Unified Logging (`os_log`) under subsystem
`dev.frithuz.bruk`, grouped by category (`boot`, `app`, `storage`, `projects`, `providers`,
`chat`, `workflow`, `mcp`, `secrets`, `github`, `work_queue`, `inbox`, `machines`,
`preferences`, `modules`, `runtime`), and the phases of each launch to Instruments
(`os_signpost`) under `boot`. The module host and what modules log go to `modules`, and the
warnings and errors of the libraries Bruk uses to `runtime`. Each record is one line, cut off
after about 960 bytes. Panics are recorded at `fault` level so `.app` crashes leave a trace in
Console.app. Secret values and raw credentials are never logged.

```sh
# Stream live operational logs across all categories
log stream --predicate 'subsystem == "dev.frithuz.bruk"'

# Include verbose debug and trace records
log stream --info --debug --predicate 'subsystem == "dev.frithuz.bruk"'

# Focus on specific categories
log stream --predicate 'subsystem == "dev.frithuz.bruk" && category IN {"workflow", "chat", "secrets"}'

# Inspect recent logs or errors from the last 10 minutes
log show --predicate 'subsystem == "dev.frithuz.bruk"' --last 10m
log show --predicate 'subsystem == "dev.frithuz.bruk" && messageType >= error' --last 10m
```
