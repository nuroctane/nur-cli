"""Exercise ACP model discovery and switching against an isolated local provider."""
import argparse
import json
import os
import queue
import subprocess
import threading
import time
import tomllib

from fake_provider import LoopbackHTTPServer, State, make_handler
from run_acp_chat_features import private_env
from run_e2e import OUT, find_binary, spawn_process, stop_tree


def run(binary):
    work = OUT / f'acp-model-controls-{time.time_ns()}'
    home, workspace = work / 'home', work / 'workspace'
    workspace.mkdir(parents=True)
    state = State([{'text': 'Model switch complete.'}], work / 'requests.jsonl')
    block_models, fetch_started, release_models = threading.Event(), threading.Event(), threading.Event()
    block_compaction, compaction_started, release_compaction = threading.Event(), threading.Event(), threading.Event()

    def handler(provider_state):
        class Handler(make_handler(provider_state)):
            def do_POST(self):
                was_blocked = block_compaction.is_set()
                if was_blocked:
                    compaction_started.set()
                    release_compaction.wait(30)
                try:
                    super().do_POST()
                except (BrokenPipeError, ConnectionAbortedError, ConnectionResetError):
                    if not was_blocked:
                        raise

            def do_GET(self):
                if self.path.rstrip('/').endswith('/models'):
                    if block_models.is_set():
                        fetch_started.set()
                        release_models.wait(30)
                    self._json(200, {'object': 'list', 'data': [
                        {'id': 'e2e-model', 'object': 'model'},
                        {'id': 'e2e-model-two', 'object': 'model'},
                    ]})
                else:
                    super().do_GET()
        return Handler

    server = LoopbackHTTPServer(('127.0.0.1', 0), handler(state))
    second_state = State([{'text': 'Provider switch complete.'}], work / 'second-requests.jsonl')
    second = LoopbackHTTPServer(('127.0.0.1', 0), handler(second_state))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    threading.Thread(target=second.serve_forever, daemon=True).start()
    env = private_env(home, server.server_port)
    env['LMSTUDIO_BASE_URL'] = f'http://127.0.0.1:{second.server_port}/v1'
    env['VLLM_BASE_URL'] = f'http://127.0.0.1:{server.server_port}/v1'
    proc = spawn_process([str(binary), 'acp'], cwd=workspace, env=env, stdin=subprocess.PIPE,
                         stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                         encoding='utf-8', start_new_session=os.name != 'nt')
    incoming = queue.Queue()
    updates = []
    form_answers = []

    def read():
        for line in proc.stdout:
            incoming.put(json.loads(line))
        incoming.put({'eof': True})

    threading.Thread(target=read, daemon=True).start()

    def next_message():
        msg = incoming.get(timeout=45)
        assert not msg.get('eof'), 'ACP process exited'
        if msg.get('method') == 'session/update':
            updates.append(msg)
        return msg

    def request(req_id, method, params, allow_error=False):
        proc.stdin.write(json.dumps({'jsonrpc': '2.0', 'id': req_id, 'method': method, 'params': params}) + '\n')
        proc.stdin.flush()
        while True:
            msg = next_message()
            if msg.get('method') == 'elicitation/create':
                properties = msg['params']['requestedSchema']['properties']
                choice = form_answers.pop(0)
                if isinstance(choice, dict):
                    result = {'action': 'accept', 'content': choice}
                else:
                    field = next((name for name in ('provider', 'model', 'jev') if name in properties), 'answer')
                    choices = properties[field]['oneOf']
                    assert not choice or any(option['const'] == choice for option in choices), choices
                    result = {'action': 'accept', 'content': {field: choice}} if choice else {'action': 'cancel'}
                proc.stdin.write(json.dumps({'jsonrpc': '2.0', 'id': msg['id'], 'result': result}) + '\n')
                proc.stdin.flush()
                continue
            if msg.get('id') == req_id:
                if allow_error:
                    return msg
                assert 'error' not in msg, msg
                return msg['result']

    try:
        request(1, 'initialize', {'protocolVersion': 1, 'clientCapabilities': {'elicitation': {'form': {}}}})
        catalog = request(7, '_nur/models', {'cwd': str(workspace)})
        assert 'e2e-model-two' in catalog.get('models', []), catalog
        assert not list((home / '.nur' / 'sessions').glob('*.json')), 'discovery created a history session'
        assert not (home / '.nur' / 'status.json').exists(), 'discovery overwrote global status'
        started = request(2, 'session/new', {'cwd': str(workspace), 'mcpServers': []})
        session = started['sessionId']
        assert any(option.get('category') == 'model' and option.get('currentValue') == 'e2e-model'
                   for option in started.get('configOptions', [])), 'current model missing from ACP options'
        assert any(option.get('category') == 'thought_level' and option.get('currentValue') == 'high'
                   for option in started.get('configOptions', [])), 'reasoning selector missing from ACP options'
        effort = request(26, 'session/set_config_option', {'sessionId': session, 'configId': 'effort', 'value': 'low'})
        assert any(option.get('category') == 'thought_level' and option.get('currentValue') == 'low'
                   for option in effort.get('configOptions', [])), 'reasoning selector did not update'
        assert tomllib.loads((home / '.nur' / 'config.toml').read_text(encoding='utf-8'))['reasoning_effort'] == 'low'
        listing = request(3, '_nur/models', {'sessionId': session})
        assert 'e2e-model-two' in listing.get('models', []), 'live provider model missing from catalog'
        with (home / '.nur' / 'config.toml').open('a', encoding='utf-8') as config:
            config.write('\n# Preserve this user comment.\n[custom_user_settings]\nuntouched = "keep-me"\n')
        changed = request(4, 'session/set_config_option', {
            'sessionId': session, 'configId': 'model', 'value': 'e2e-model-two'})
        assert any(option.get('category') == 'model' and option.get('currentValue') == 'e2e-model-two'
                   for option in changed.get('configOptions', [])), changed
        config_path = home / '.nur' / 'config.toml'
        form_answers.append('hosted')
        request(24, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/jev use'}]})
        assert not form_answers and tomllib.loads(config_path.read_text(encoding='utf-8'))['typesafe']['base_url'] == '', 'Jev hosted choice was not applied'
        before_cancel = config_path.read_text(encoding='utf-8')
        form_answers.append(None)
        request(25, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/jev use'}]})
        assert not form_answers and config_path.read_text(encoding='utf-8') == before_cancel, 'cancel changed Jev configuration'
        config = tomllib.loads(config_path.read_text(encoding='utf-8'))
        assert config['model'] == 'e2e-model-two' and config['provider'] == 'vllm', config
        assert config['custom_user_settings']['untouched'] == 'keep-me'
        assert '# Preserve this user comment.' in config_path.read_text(encoding='utf-8')
        request(5, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': 'Confirm the model'}]})
        requests = [json.loads(line) for line in (work / 'requests.jsonl').read_text(encoding='utf-8').splitlines()]
        assert requests[-1]['model'] == 'e2e-model-two', 'next turn used the old model'
        request(27, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/jev off'}]})
        block_compaction.set()
        def cancel_compaction():
            assert compaction_started.wait(30), 'compaction did not reach the provider'
            proc.stdin.write(json.dumps({'jsonrpc': '2.0', 'method': 'session/cancel', 'params': {'sessionId': session}}) + '\n')
            proc.stdin.flush()
        threading.Thread(target=cancel_compaction, daemon=True).start()
        cancelled_compaction = request(28, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/compact'}]})
        release_compaction.set()
        block_compaction.clear()
        assert cancelled_compaction['stopReason'] == 'cancelled', 'compaction ignored cancellation'
        request(29, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/pwd'}]})
        refused = request(6, 'session/set_config_option', {
            'sessionId': session, 'configId': 'model', 'value': ''}, allow_error=True)
        assert refused.get('error'), 'an empty model was silently accepted'
        switched = request(8, 'session/set_config_option', {
            'sessionId': session, 'configId': 'provider', 'value': 'lmstudio'})
        assert any(option.get('id') == 'provider' and option.get('currentValue') == 'lmstudio'
                   for option in switched.get('configOptions', [])), switched
        config = tomllib.loads(config_path.read_text(encoding='utf-8'))
        assert config['provider'] == 'lmstudio' and config['model'] == 'local-model', config
        assert config['custom_user_settings']['untouched'] == 'keep-me'
        request(9, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': 'Confirm provider'}]})
        requests = [json.loads(line) for line in (work / 'second-requests.jsonl').read_text(encoding='utf-8').splitlines()]
        assert requests[-1]['model'] == 'e2e-model', 'provider switch did not change the running route'
        rejected = request(10, 'session/set_config_option', {
            'sessionId': session, 'configId': 'provider', 'value': 'not-a-provider'}, allow_error=True)
        assert rejected.get('error'), 'unknown provider was accepted'
        rejected = request(11, 'session/set_config_option', {
            'sessionId': session, 'configId': 'provider', 'value': 'openai'}, allow_error=True)
        assert rejected.get('error', {}).get('code') == -32000, rejected
        assert tomllib.loads(config_path.read_text(encoding='utf-8'))['provider'] == 'lmstudio'
        rejected = request(17, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/provider openai'}]}, allow_error=True)
        assert rejected.get('error', {}).get('code') == -32000, rejected
        assert tomllib.loads(config_path.read_text(encoding='utf-8'))['provider'] == 'lmstudio'
        request(12, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/provider vllm'}]})
        assert tomllib.loads(config_path.read_text(encoding='utf-8'))['provider'] == 'vllm'
        assert any('Provider switched to vllm' in json.dumps(update) for update in updates), updates
        form_answers.extend(['_nur_next_page', '_nur_next_page', 'lmstudio'])
        request(13, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/provider'}]})
        assert not form_answers and tomllib.loads(config_path.read_text(encoding='utf-8'))['provider'] == 'lmstudio'
        form_answers.append(None)
        request(14, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/provider'}]})
        assert not form_answers and tomllib.loads(config_path.read_text(encoding='utf-8'))['provider'] == 'lmstudio'
        start = len(updates)
        request(23, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/provider lm-studio'}]})
        assert any('Provider switched to lmstudio' in json.dumps(update) for update in updates[start:]), 'provider alias did not resolve'
        request(15, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/provider vllm'}]})
        state.replies.extend([
            {'tool_calls': [{'name': 'question', 'arguments': {
                'question': 'Which track?', 'options': [{'label': 'Stable'}, {'label': 'Preview'}]}}]},
            {'text': 'Using Stable.'},
        ])
        form_answers.append('Stable')
        request(16, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': 'Ask me to choose a track'}]})
        assert not form_answers, 'question tool did not show a choice card'
        requests = [json.loads(line) for line in (work / 'requests.jsonl').read_text(encoding='utf-8').splitlines()]
        assert 'Stable' in json.dumps(requests[-1]), 'the provider did not receive the selected answer'
        state.replies.extend([
            {'tool_calls': [{'name': 'question', 'arguments': {
                'question': 'Which tracks?', 'multiSelect': True,
                'options': [{'label': 'Stable'}, {'label': 'Preview'}]}}]},
            {'text': 'Tracks selected.'},
        ])
        form_answers.append({'choices': ['Stable', 'Preview'], 'choices_custom': 'Custom track'})
        request(18, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': 'Ask about tracks'}]})
        requests = [json.loads(line) for line in (work / 'requests.jsonl').read_text(encoding='utf-8').splitlines()]
        answer = json.dumps(requests[-1])
        assert all(value in answer for value in ['Stable', 'Preview', 'Custom track']), 'multi-select or custom answer was lost'
        form_answers.append('e2e-model-two')
        request(19, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/model'}]})
        assert not form_answers, '/model did not open the model choice card'
        assert tomllib.loads(config_path.read_text(encoding='utf-8'))['model'] == 'e2e-model-two'
        form_answers.append(None)
        request(20, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/model'}]})
        assert tomllib.loads(config_path.read_text(encoding='utf-8'))['model'] == 'e2e-model-two', 'cancel changed the model'
        request(21, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/model e2e-model'}]})
        assert tomllib.loads(config_path.read_text(encoding='utf-8'))['model'] == 'e2e-model'
        block_models.set()
        def cancel_catalog():
            assert fetch_started.wait(30), 'model catalog did not start'
            proc.stdin.write(json.dumps({'jsonrpc': '2.0', 'method': 'session/cancel', 'params': {'sessionId': session}}) + '\n')
            proc.stdin.flush()
        threading.Thread(target=cancel_catalog, daemon=True).start()
        cancelled = request(22, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/model'}]})
        release_models.set()
        block_models.clear()
        assert cancelled['stopReason'] == 'cancelled', cancelled
        print('PASS acp-live-model-selection')
    finally:
        release_compaction.set()
        release_models.set()
        stop_tree(proc)
        server.shutdown()
        server.server_close()
        second.shutdown()
        second.server_close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--bin')
    run(find_binary(parser.parse_args().bin))
