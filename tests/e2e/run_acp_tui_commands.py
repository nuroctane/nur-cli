"""TUI slash commands in an ACP chat run the TUI's own code, and the state they set reaches later turns."""
import argparse
import json
import os
import queue
import subprocess
import threading
import time

from fake_provider import LoopbackHTTPServer, State, make_handler
from run_acp_chat_features import private_env
from run_e2e import OUT, find_binary, spawn_process, stop_tree

GOAL = 'ship the TUI_BRIDGE_GOAL_5521 release'
NOTE = 'remember BTW_BRIDGE_NOTE_8813'


def run(binary):
    work = OUT / f'acp-tui-commands-{time.time_ns()}'
    home, workspace = work / 'home', work / 'workspace'
    workspace.mkdir(parents=True)
    log = work / 'requests.jsonl'
    state = State([{'text': 'Goal turn done.'}, {'text': 'Plain turn done.'}, {'text': 'Spare.'}], log)
    server = LoopbackHTTPServer(('127.0.0.1', 0), make_handler(state))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    env = private_env(home, server.server_port)
    proc = spawn_process([str(binary), 'acp'], cwd=workspace, env=env, stdin=subprocess.PIPE,
                         stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                         encoding='utf-8', start_new_session=os.name != 'nt')
    incoming, texts = queue.Queue(), []

    def read():
        for line in proc.stdout:
            incoming.put(json.loads(line))
        incoming.put({'eof': True})

    threading.Thread(target=read, daemon=True).start()

    def request(req_id, method, params):
        proc.stdin.write(json.dumps({'jsonrpc': '2.0', 'id': req_id, 'method': method, 'params': params}) + '\n')
        proc.stdin.flush()
        while True:
            msg = incoming.get(timeout=120)
            assert not msg.get('eof'), 'ACP process exited (stdout must stay protocol-only)'
            if msg.get('method') == 'session/update':
                content = msg['params']['update'].get('content', {})
                if isinstance(content, dict) and content.get('text'):
                    texts.append(content['text'])
            elif msg.get('id') == req_id:
                return msg

    def prompt(req_id, session, text):
        start = len(texts)
        reply = request(req_id, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': text}]})
        assert 'error' not in reply, reply
        return '\n'.join(texts[start:])

    def bodies():
        return [line for line in log.read_text(encoding='utf-8').splitlines()] if log.exists() else []

    try:
        request(1, 'initialize', {'protocolVersion': 1, 'clientCapabilities': {'elicitation': {'form': {}}}})
        started = request(2, 'session/new', {'cwd': str(workspace), 'mcpServers': []})['result']
        session = started['sessionId']

        config = prompt(3, session, '/config')
        assert 'config (' in config and 'base_url' in config, config
        assert 'not available in chat' not in config, config

        assert 'chat' in prompt(4, session, '/new').lower()

        prompt(5, session, '/bro')
        assert 'noted' in prompt(6, session, f'/btw {NOTE}')
        prompt(7, session, f'/goal {GOAL}')
        prompt(8, session, 'hello after the commands')
        sent = '\n'.join(bodies())
        assert GOAL in sent, 'the goal never reached the provider'
        assert NOTE in sent, 'the /btw note never reached the provider'
        assert '[style] Talk like a friend' in sent, '/bro did not change the next turn'
        print('PASS acp-tui-command-bridge', flush=True)
    finally:
        stop_tree(proc)
        server.shutdown()
        server.server_close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--bin')
    run(find_binary(parser.parse_args().bin))
