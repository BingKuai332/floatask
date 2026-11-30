import http.server,json,pathlib,subprocess,sys,tempfile,threading
class Api(http.server.BaseHTTPRequestHandler):
 def do_POST(self):
  data=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
  if self.path=='/v1/models/gemini-test:generateContent':
   assert self.headers['x-goog-api-key']=='mock-only' and 'contents' in data
   output={'candidates':[{'content':{'parts':[{'text':'OK'}]}}]}
  elif self.path=='/v1/messages':
   assert self.headers['x-api-key']=='mock-only' and data['model']=='claude-test'
   if data["stream"]:
    attachment = data["messages"][-1]["content"][1]["source"]
    assert attachment["media_type"] == "image/jpeg" and attachment["data"].startswith("/9j/")
    events = [{"type":"content_block_delta","delta":{"type":"text_delta","text":text}}
              for text in ("Screenshot ", "stream ", "OK")]
    payload = "".join("data: " + json.dumps(event) + "\n\n" for event in events).encode()
    self.send_response(200)
    self.send_header('Content-Type','text/event-stream')
    self.send_header('Content-Length',str(len(payload)))
    self.end_headers()
    self.wfile.write(payload)
    return
   output={'content':[{'type':'text','text':'OK'}]}
  else:
   self.send_error(404,self.path);return
  b=json.dumps(output).encode()
  self.send_response(200);self.send_header('Content-Type','application/json');self.send_header('Content-Length',str(len(b)));self.end_headers();self.wfile.write(b)
def main():
 default_exe = pathlib.Path(__file__).parent/'target/ui-smoke/release/floatask-webview.exe'
 executable = (pathlib.Path(sys.argv[1]) if len(sys.argv) > 1 else default_exe).resolve()
 if not executable.is_file():
  raise SystemExit(f'Missing UI smoke executable: {executable}. Build it with --features ui-smoke.')
 with http.server.ThreadingHTTPServer(('127.0.0.1',0),Api) as server:
  threading.Thread(target=server.serve_forever,daemon=True).start()
  try:
   with tempfile.TemporaryDirectory(prefix='floatask-webview-smoke-',ignore_cleanup_errors=True) as data_dir:
    process = subprocess.Popen([str(executable),'--data-dir',data_dir,'--settings',
                                f'--test-endpoint=http://127.0.0.1:{server.server_port}'])
    try:
     status = process.wait(timeout=22)
     report = pathlib.Path(data_dir)/'smoke-result.json'
     if status != 0 or not report.is_file():
      raise RuntimeError(f'UI smoke executable exited with status {status} without a test result')
     result = json.loads(report.read_text(encoding='utf8'))
     print(result)
     if not result.get('ok'):
      raise RuntimeError('UI smoke checks failed')
    finally:
     if process.poll() is None:
      process.kill()
      process.wait()
  finally:
   server.shutdown()
if __name__=='__main__':main()

