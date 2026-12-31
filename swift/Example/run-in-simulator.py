#!/usr/bin/env python3
"""Runs the example app's tests in an iOS simulator against a reference host on this Mac.

It plays three parts the test can't: a model server that streams a fixed answer, the
reference host (built from ../../rust, listening on 127.0.0.1 only, with a state folder
that is deleted afterwards), and the person at the host, who approves only when the check
phrase the app shows is the one the host shows.

    python3 run-in-simulator.py "platform=iOS Simulator,name=iPhone 17 Pro"

Needs ../build.sh to have run. Uses the Python standard library only.
"""
import http.server
import json
import os
import pathlib
import socket
import subprocess
import sys
import tempfile
import threading

HERE = pathlib.Path(__file__).resolve().parent
RUST = HERE.parent.parent / "rust"
ANSWER = ["Hello", " from", " the", " stub", " model."]


class StubModel(http.server.BaseHTTPRequestHandler):
    """POST /v1/chat/completions, streamed, with the same words every time."""

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path != "/v1/chat/completions" or request.get("stream") is not True:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Connection", "close")
        self.end_headers()

        def chunk(delta, finish=None):
            data = {
                "id": "stub-1", "object": "chat.completion.chunk", "created": 0,
                "model": request["model"],
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
            }
            self.wfile.write(b"data: " + json.dumps(data).encode() + b"\n\n")
            self.wfile.flush()

        chunk({"role": "assistant", "content": ""})
        for word in ANSWER:
            chunk({"content": word})
        chunk({}, "stop")
        self.wfile.write(b"data: [DONE]\n\n")

    def log_message(self, *_):
        pass


def free_udp_port():
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    destination = sys.argv[1]

    subprocess.run(["cargo", "build", "--locked", "-p", "oml-ref-host"], cwd=RUST, check=True)
    meta = json.loads(subprocess.run(
        ["cargo", "metadata", "--locked", "--format-version", "1", "--no-deps"],
        cwd=RUST, check=True, capture_output=True).stdout)
    host_program = pathlib.Path(meta["target_directory"]) / "debug" / "oml-ref-host"

    model = http.server.ThreadingHTTPServer(("127.0.0.1", 0), StubModel)
    threading.Thread(target=model.serve_forever, daemon=True).start()

    with tempfile.TemporaryDirectory() as state:
        os.chmod(state, 0o700)
        (pathlib.Path(state) / "models.json").write_text(json.dumps([{
            "id": "stub", "type": "chat", "context_tokens": 8192, "languages": ["en"],
            "runs_on_this_computer": True}]))
        host = subprocess.Popen(
            [host_program, "pair", "--listen", f"127.0.0.1:{free_udp_port()}",
             "--state", state, "--name", "Example host",
             "--upstream", f"http://127.0.0.1:{model.server_address[1]}"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        try:
            sys.exit(run(host, destination))
        finally:
            host.kill()
            host.wait()


def run(host, destination):
    # The offer is the line after the host's sentence about copying it.
    offer = None
    for line in host.stdout:
        if "copy this text into it" in line:
            offer = host.stdout.readline().strip()
            break
    if not offer:
        print("the host showed no offer", file=sys.stderr)
        return 1

    phrases = {}
    both = threading.Event()
    approved = threading.Event()

    def note(who, phrase):
        phrases[who] = "".join(phrase.split())
        if len(phrases) == 2:
            both.set()

    def watch_host():
        for line in host.stdout:
            sys.stdout.write("host | " + line)
            if line.startswith("Check phrase:") and "host" not in phrases:
                note("host", line.split(":", 1)[1])
            # It follows the last question on the same line.
            if "Approved. The app is paired." in line:
                approved.set()

    threading.Thread(target=watch_host, daemon=True).start()

    tests = subprocess.Popen(
        ["xcodebuild", "test", "-project", "OmlExample.xcodeproj", "-scheme", "OmlExample",
         "-destination", destination],
        cwd=HERE, env={**os.environ, "TEST_RUNNER_OML_OFFER": offer},
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)

    def watch_tests():
        for line in tests.stdout:
            if line.startswith("OML-PHRASE "):
                note("app", line.split(" ", 1)[1])
            if "Test Case" in line or "Executed" in line or "error" in line or "** TEST" in line:
                sys.stdout.write("test | " + line)

    threading.Thread(target=watch_tests, daemon=True).start()
    try:
        # The person at the host: approve the one capability, keep both limits, and type the
        # phrase only if the app shows the same one. Anything else refuses.
        while not both.wait(timeout=1):
            if tests.poll() is not None:
                break
        if both.is_set() and phrases["host"] == phrases["app"]:
            host.stdin.write("\n\n\n" + phrases["host"] + "\n")
        else:
            print(f"the check phrases differ or one is missing: {phrases}", file=sys.stderr)
            host.stdin.write("\n\n\nno\n")
        host.stdin.flush()

        code = tests.wait()
        if code == 0 and not approved.is_set():
            print("the tests passed but the host approved nothing", file=sys.stderr)
            return 1
        return code
    finally:
        # Also when this script is stopped or fails: no test run is left behind.
        if tests.poll() is None:
            tests.kill()


if __name__ == "__main__":
    main()
