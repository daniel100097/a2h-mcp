import base64, json, os, urllib.request
name, text, path = "YOUR NAME", "YOUR TEXT", "/path/to/report.pdf"
file = {"name": os.path.basename(path), "base64": base64.b64encode(open(path, "rb").read()).decode()}
call = {"name": "send", "arguments": {"name": name, "text": text, "file": file}}
body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": call}).encode()
headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
print(urllib.request.urlopen(urllib.request.Request("SERVER_URL", body, headers)).read().decode())
