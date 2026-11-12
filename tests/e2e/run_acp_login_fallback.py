"""Verify the chat sign-in command opens Nur's real provider picker."""
import argparse
import threading
import time

from fake_provider import State, make_handler
from run_acp_chat_features import private_env
from run_e2e import OUT, find_binary
from run_startup import LoopbackHTTPServer, Terminal


def run(binary):
    work = OUT / f'acp-login-fallback-{time.time_ns()}'
    home, workspace = work / 'home', work / 'workspace'
    workspace.mkdir(parents=True)
    state = State([], work / 'requests.jsonl')
    server = LoopbackHTTPServer(('127.0.0.1', 0), make_handler(state))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    env = private_env(home, server.server_port)
    terminal = None
    try:
        terminal = Terminal(binary, workspace, env, args=['/login'], columns=120, rows=32)
        terminal.until('choose a provider', timeout=45)
        print('PASS acp-login-opens-provider-picker', flush=True)
    finally:
        if terminal:
            terminal.close()
        server.shutdown()
        server.server_close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--bin')
    run(find_binary(parser.parse_args().bin))
