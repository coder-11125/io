#!/usr/bin/env python3
"""A tiny language server for io's lsp tool tests.

It speaks LSP over stdio with Content-Length framing and knows one trick per
request:
- definition / references: every whole-word occurrence of the identifier at
  the position, in the requested document (definition = the first one);
- hover: "symbol `name`";
- documentSymbol: each line starting with "def NAME" as a function;
- workspace/symbol: the same, for every document opened so far, matching the query;
- diagnostics: published on open/change, one warning per line containing
  "TODO". Before the first publish it reports work in progress ($/progress)
  and asks the client a question (workspace/configuration), like real
  servers do. With MOCK_LSP_SLOW_INDEX set it answers definition requests
  with [] until indexing "finishes" 1.5 s after start, to exercise retries.
"""
import json
import os
import re
import sys
import time

docs = {}
started = time.time()
slow = bool(os.environ.get("MOCK_LSP_SLOW_INDEX"))
next_id = 1000


def send(msg):
    body = json.dumps(msg).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()


def read():
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        line = line.strip()
        if not line:
            if length is not None:
                break
            continue
        k, _, v = line.decode().partition(":")
        if k.lower() == "content-length":
            length = int(v.strip())
    return json.loads(sys.stdin.buffer.read(length))


def word_at(text, line, char):
    lines = text.split("\n")
    if line >= len(lines):
        return None
    l = lines[line]
    for m in re.finditer(r"\w+", l):
        if m.start() <= char <= m.end():
            return m.group(0)
    return None


def occurrences(uri, word):
    out = []
    for i, l in enumerate(docs[uri].split("\n")):
        for m in re.finditer(r"\b%s\b" % re.escape(word), l):
            out.append({"uri": uri, "range": {"start": {"line": i, "character": m.start()},
                                               "end": {"line": i, "character": m.end()}}})
    return out


def publish(uri):
    global next_id
    send({"jsonrpc": "2.0", "id": next_id, "method": "workspace/configuration",
          "params": {"items": [{"section": "mock"}]}})
    next_id += 1
    send({"jsonrpc": "2.0", "method": "$/progress", "params": {"token": "t", "value": {"kind": "begin", "title": "check"}}})
    diags = []
    for i, l in enumerate(docs[uri].split("\n")):
        if "TODO" in l:
            diags.append({"range": {"start": {"line": i, "character": l.index("TODO")},
                                    "end": {"line": i, "character": l.index("TODO") + 4}},
                          "severity": 2, "source": "mock", "message": "unfinished work"})
    send({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {"uri": uri, "diagnostics": diags}})
    send({"jsonrpc": "2.0", "method": "$/progress", "params": {"token": "t", "value": {"kind": "end"}}})


def symbols(uri):
    out = []
    for i, l in enumerate(docs[uri].split("\n")):
        m = re.match(r"def (\w+)", l)
        if m:
            out.append((m.group(1), i))
    return out


while True:
    msg = read()
    if msg is None:
        break
    method, mid, params = msg.get("method"), msg.get("id"), msg.get("params") or {}
    if method is None:
        continue  # a reply to our configuration request
    if method == "initialize":
        if slow:
            send({"jsonrpc": "2.0", "method": "$/progress", "params": {"token": "idx", "value": {"kind": "begin", "title": "indexing"}}})
        send({"jsonrpc": "2.0", "id": mid, "result": {"capabilities": {"definitionProvider": True}}})
    elif method == "textDocument/didOpen":
        docs[params["textDocument"]["uri"]] = params["textDocument"]["text"]
        publish(params["textDocument"]["uri"])
    elif method == "textDocument/didChange":
        docs[params["textDocument"]["uri"]] = params["contentChanges"][-1]["text"]
        publish(params["textDocument"]["uri"])
    elif method in ("textDocument/definition", "textDocument/references", "textDocument/hover"):
        uri = params["textDocument"]["uri"]
        word = word_at(docs[uri], params["position"]["line"], params["position"]["character"])
        if method == "textDocument/hover":
            result = {"contents": {"kind": "markdown", "value": "symbol `%s`" % word}} if word else None
        else:
            occ = occurrences(uri, word) if word else []
            result = occ[:1] if method == "textDocument/definition" else occ
            if slow and method == "textDocument/definition":
                if time.time() - started < 1.5:
                    result = []
                else:
                    send({"jsonrpc": "2.0", "method": "$/progress", "params": {"token": "idx", "value": {"kind": "end"}}})
        send({"jsonrpc": "2.0", "id": mid, "result": result})
    elif method == "textDocument/documentSymbol":
        uri = params["textDocument"]["uri"]
        result = [{"name": n, "kind": 12, "range": {"start": {"line": i, "character": 0}, "end": {"line": i, "character": 1}},
                   "selectionRange": {"start": {"line": i, "character": 4}, "end": {"line": i, "character": 5}}}
                  for n, i in symbols(uri)]
        send({"jsonrpc": "2.0", "id": mid, "result": result})
    elif method == "workspace/symbol":
        result = []
        for uri in docs:
            for n, i in symbols(uri):
                if params["query"] in n:
                    result.append({"name": n, "kind": 12, "location": {"uri": uri, "range": {
                        "start": {"line": i, "character": 4}, "end": {"line": i, "character": 5}}}})
        send({"jsonrpc": "2.0", "id": mid, "result": result})
    elif method == "shutdown":
        send({"jsonrpc": "2.0", "id": mid, "result": None})
    elif mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "method not found"}})
