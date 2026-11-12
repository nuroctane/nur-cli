"""Sign in from inside a signed-out ACP chat: /login takes a masked key and the same chat then answers."""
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

KEY = 'sk-e2e-in-chat-login'


def run(binary):
    work = OUT / f'acp-login-{time.time_ns()}'
    home, workspace = work / 'home', work / 'workspace'
    workspace.mkdir(parents=True)
    state = State([{'text': 'Signed-in reply.'}], work / 'requests.jsonl')
    bearers = []

    class Handler(make_handler(state)):
        def do_POST(self):
            bearers.append(self.headers.get('authorization', ''))
            super().do_POST()

    server = LoopbackHTTPServer(('127.0.0.1', 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    env = private_env(home, 1)
    env['VLLM_BASE_URL'] = f'http://127.0.0.1:{server.server_port}/v1'
    (home / '.nur' / 'config.toml').write_text(
        'provider = "openai"\nmodel = "gpt-4o"\n[auth]\nimport_fallback = false\n', encoding='utf-8')
    proc = spawn_process([str(binary), 'acp'], cwd=workspace, env=env, stdin=subprocess.PIPE,
                         stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                         encoding='utf-8', start_new_session=os.name != 'nt')
    incoming, texts, forms = queue.Queue(), [], []

    def read():
        for line in proc.stdout:
            incoming.put(json.loads(line))
        incoming.put({'eof': True})

    threading.Thread(target=read, daemon=True).start()

    def request(req_id, method, params):
        proc.stdin.write(json.dumps({'jsonrpc': '2.0', 'id': req_id, 'method': method, 'params': params}) + '\n')
        proc.stdin.flush()
        while True:
            msg = incoming.get(timeout=60)
            assert not msg.get('eof'), 'ACP process exited'
            if msg.get('method') == 'session/update':
                content = msg['params']['update'].get('content', {})
                texts.append(content.get('text', '') if isinstance(content, dict) else '')
            elif msg.get('method') == 'elicitation/create':
                forms.append(msg['params'])
                answer = {'action': 'accept', 'content': {'api_key': KEY}}
                proc.stdin.write(json.dumps({'jsonrpc': '2.0', 'id': msg['id'], 'result': answer}) + '\n')
                proc.stdin.flush()
            elif msg.get('id') == req_id:
                return msg

    def prompt(req_id, session, text):
        return request(req_id, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': text}]})

    try:
        initialized = request(1, 'initialize', {'protocolVersion': 1, 'clientCapabilities': {
            'elicitation': {'form': {}}, '_meta': {'nur': {'secretFields': True}}}})
        assert initialized['result']['_meta']['nur']['signIn'] is True, initialized
        session = request(2, 'session/new', {'cwd': str(workspace), 'mcpServers': []})['result']['sessionId']
        refused = prompt(3, session, 'hello')
        assert refused.get('error', {}).get('code') == -32000, refused
        assert not bearers, 'a signed-out chat reached a provider'

        signed_in = prompt(4, session, '/login vllm')
        assert signed_in.get('result', {}).get('stopReason') == 'end_turn', signed_in
        field = forms[0]['requestedSchema']['properties']['api_key']
        assert field['_meta'] == {'secret': True}, field
        assert any('Signed in to vLLM (local) with an API key' in text for text in texts), texts
        assert all(KEY not in text for text in texts), 'the key was echoed into the chat'

        answered = prompt(5, session, 'hello again')
        assert answered.get('result', {}).get('stopReason') == 'end_turn', answered
        assert bearers and bearers[-1] == f'Bearer {KEY}', bearers
        print('PASS acp-in-chat-login', flush=True)
    finally:
        stop_tree(proc)
        server.shutdown()
        server.server_close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--bin')
    run(find_binary(parser.parse_args().bin))
