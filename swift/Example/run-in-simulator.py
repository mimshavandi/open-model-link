#!/usr/bin/env python3
"""Runs the example app's tests in an iOS simulator against a reference host on this Mac.

It plays three parts the test can't: a model server that streams a fixed answer, the
reference host (built from ../../rust, listening on 127.0.0.1 only, with a state folder
that is deleted afterwards), and the person at the host, who approves only when the check
phrase the app shows is the one the host shows.

    python3 run-in-simulator.py "platform=iOS Simulator,name=iPhone 17 Pro"

Needs ../build.sh to have run. Uses the Python standard library only. The whole run has
a time limit, and however it ends (done, failed, too slow, stopped with Ctrl-C or
SIGTERM), the host, the test run and what they started are stopped.
"""
import http.server
import json
import os
import pathlib
import signal
import socket
import subprocess
import sys
import tempfile
import threading

HERE = pathlib.Path(__file__).resolve().parent
RUST = HERE.parent.parent / "rust"
ANSWER = ["Hello", " from", " the", " stub", " model."]
# A request whose last message says this gets the first two words, then the model goes away.
CUT_OFF = "Cut off."

# The tests that pair, by the name of the variable their offer arrives in.
OFFERS = ["OML_OFFER", "OML_OFFER_HOSTS", "OML_OFFER_KEY_FAILS", "OML_OFFER_RECONNECT", "OML_OFFER_FORGET",
          "OML_OFFER_REVOKE", "OML_OFFER_FORGET_ALL"]
# The test with this offer fails to keep its key after the host approved: the host must end
# up with no grant.
ENDS_WITHOUT_GRANT = "OML_OFFER_KEY_FAILS"
# For everything after the host is built: a first build of the app, then the tests.
DEADLINE_SECONDS = 20 * 60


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
        if request["messages"][-1].get("content") == CUT_OFF:
            for word in ANSWER[:2]:
                chunk({"content": word})
            # No end of the answer: the connection just closes.
            return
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


def stop(process):
    """Ends a program started in a session of its own, with everything it started."""
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    process.wait()


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    destination = sys.argv[1]
    # A plain kill ends the script through its `finally` blocks, like Ctrl-C does.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    signal.signal(signal.SIGHUP, lambda *_: sys.exit(129))

    subprocess.run(["cargo", "build", "--locked", "-p", "oml-ref-host"], cwd=RUST, check=True)
    meta = json.loads(subprocess.run(
        ["cargo", "metadata", "--locked", "--format-version", "1", "--no-deps"],
        cwd=RUST, check=True, capture_output=True).stdout)
    host_program = pathlib.Path(meta["target_directory"]) / "debug" / "oml-ref-host"

    model = http.server.ThreadingHTTPServer(("127.0.0.1", 0), StubModel)
    threading.Thread(target=model.serve_forever, daemon=True).start()

    with tempfile.TemporaryDirectory() as states:
        hosts = []
        restarts = {}
        late = threading.Event()

        def too_late():
            # Ending the hosts ends every wait below: they all watch a host or the tests.
            late.set()
            for host in hosts:
                stop(host)

        deadline = threading.Timer(DEADLINE_SECONDS, too_late)
        deadline.start()
        try:
            # One host for each test that pairs: an offer works once.
            for name in OFFERS:
                state = pathlib.Path(states) / name
                state.mkdir(mode=0o700)
                (state / "models.json").write_text(json.dumps([{
                    "id": "stub", "type": "chat", "context_tokens": 8192, "languages": ["en"],
                    "runs_on_this_computer": True}]))
                listen = f"127.0.0.1:{free_udp_port()}"
                upstream = f"http://127.0.0.1:{model.server_address[1]}"
                hosts.append(subprocess.Popen(
                    [host_program, "pair", "--listen", listen,
                     "--state", state, "--name", "Example host", "--upstream", upstream],
                    stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
                    start_new_session=True))
                # The same host again, from its saved state: for the test that needs a restart.
                restarts[name] = [host_program, "run", "--listen", listen, "--state", state,
                                  "--name", "Example host", "--upstream", upstream]
            code = run(hosts, destination, late, restarts)
            if late.is_set():
                print(f"stopped: not done after {DEADLINE_SECONDS} seconds", file=sys.stderr)
                code = 1
            sys.exit(code)
        finally:
            deadline.cancel()
            for host in hosts:
                stop(host)


class Person:
    """The person at one host: approves the one capability, keeps both limits, and types
    the check phrase only if the app has shown the same one. Anything else refuses."""

    def __init__(self, name, host, shown_by_app, tests_over):
        self.name = name
        self.host = host
        self.shown_by_app = shown_by_app
        self.tests_over = tests_over
        self.approved = threading.Event()
        self.no_grant = threading.Event()
        # The app id the host showed on its approval screen: what `revoke` needs.
        self.app_id = None
        # The offer is the line after the host's sentence about copying it.
        self.offer = None
        for line in host.stdout:
            if "copy this text into it" in line:
                self.offer = host.stdout.readline().strip()
                break
        threading.Thread(target=self.watch, daemon=True).start()

    def watch(self):
        answered = False
        for line in self.host.stdout:
            sys.stdout.write("host | " + line)
            if line.startswith("App id:"):
                self.app_id = line.split(":", 1)[1].strip()
            if line.startswith("Check phrase:") and not answered:
                answered = True
                phrase = "".join(line.split(":", 1)[1].split())
                threading.Thread(target=self.answer, args=(phrase,), daemon=True).start()
            # It follows the last question on the same line.
            if "Approved. The app is paired." in line:
                self.approved.set()
            if line.startswith("No app is paired."):
                self.no_grant.set()

    def revoke(self):
        """Revokes the app this host approved, as its user would."""
        print(f"revoking the app at the host of {self.name}", flush=True)
        self.host.stdin.write(f"revoke {self.app_id}\n")
        self.host.stdin.flush()

    def has_no_grant(self):
        """Asks the host for its list of paired apps, as its user would."""
        self.host.stdin.write("list\n")
        self.host.stdin.flush()
        return self.no_grant.wait(timeout=10)

    def answer(self, phrase):
        # Only what the app showed for this host's own offer counts.
        shown = (self.name, phrase)
        while shown not in self.shown_by_app and not self.tests_over.wait(timeout=0.2):
            pass
        if shown not in self.shown_by_app:
            print(f"the app never showed the host's check phrase {phrase}", file=sys.stderr)
            phrase = "no"
        if self.host.poll() is None:
            self.host.stdin.write("\n\n\n" + phrase + "\n")
            self.host.stdin.flush()


def restart(hosts, index, command):
    """Stops a host and starts it again from its saved state, on the same port, so that
    the app's kept connection is over but its grant is not."""
    stop(hosts[index])
    print(f"restarting the host of {OFFERS[index]}", flush=True)
    hosts[index] = subprocess.Popen(
        command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, start_new_session=True)

    def echo(host):
        for line in host.stdout:
            sys.stdout.write("host | " + line)

    threading.Thread(target=echo, args=(hosts[index],), daemon=True).start()


def run(hosts, destination, late, restarts):
    shown_by_app = set()
    tests_over = threading.Event()
    people = [Person(name, host, shown_by_app, tests_over) for name, host in zip(OFFERS, hosts)]
    if not all(person.offer for person in people):
        print("a host showed no offer", file=sys.stderr)
        return 1

    offers = {f"TEST_RUNNER_{name}": person.offer for name, person in zip(OFFERS, people)}
    tests = subprocess.Popen(
        ["xcodebuild", "test", "-project", "OmlExample.xcodeproj", "-scheme", "OmlExample",
         "-destination", destination],
        cwd=HERE, env={**os.environ, **offers},
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, start_new_session=True)

    def watch_tests():
        for line in tests.stdout:
            if line.startswith("OML-PHRASE "):
                _, name, phrase = line.split(" ", 2)
                shown_by_app.add((name, "".join(phrase.split())))
            if line.startswith("OML-REVOKE "):
                people[OFFERS.index(line.split()[1])].revoke()
            if line.startswith("OML-RESTART "):
                name = line.split()[1]
                restart(hosts, OFFERS.index(name), restarts[name])
            if "Test Case" in line or "Executed" in line or "error" in line or "** TEST" in line:
                sys.stdout.write("test | " + line)

    threading.Thread(target=watch_tests, daemon=True).start()
    try:
        while tests.poll() is None and not late.is_set():
            late.wait(timeout=1)
        if late.is_set():
            return 1
        code = tests.returncode
        if code == 0 and not all(person.approved.is_set() for person in people):
            print("the tests passed but a host approved nothing", file=sys.stderr)
            return 1
        if code == 0:
            for person in people:
                if person.name == ENDS_WITHOUT_GRANT and not person.has_no_grant():
                    print("the host still lists the app whose key was not kept", file=sys.stderr)
                    return 1
        return code
    finally:
        # Also when this script is stopped or fails: no test run is left behind.
        tests_over.set()
        stop(tests)


if __name__ == "__main__":
    main()
