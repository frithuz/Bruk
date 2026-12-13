# Ask an agent about Bruk

Add this entry in your MCP client's configuration and restart the client.

```json
{
  "mcpServers": {
    "bruk-help": {
      "command": "/Applications/Bruk.app/Contents/MacOS/Bruk",
      "args": ["mcp"]
    }
  }
}
```

The client starts a local copy over standard input and output. It works before first launch
and while Bruk is closed. Leave the name `bruk` for Bruk's private subagent server.

By default the server sees only bundled material and what the client sends in a call.
Your client can send questions, drafts and results to its model. Leave credentials out of
examples. You choose what to save or run. Remove the entry and restart the client to turn it off.
