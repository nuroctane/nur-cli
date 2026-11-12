"""ACP explicit skill invocation against Nur's real process and a fake provider."""
import argparse
import json
import os
import queue
import re
import subprocess
import threading
import time
import tomllib

from fake_provider import LoopbackHTTPServer, State, make_handler
from run_e2e import OUT, find_binary, isolated_env, spawn_process, stop_tree


def private_env(home, port):
    env = isolated_env(home, port, warm_skills=False)
    for key in list(env):
        if key.startswith(('TYPESAFE_', 'JEV_')) or key.upper() in ('HTTP_PROXY', 'HTTPS_PROXY', 'ALL_PROXY'):
            env.pop(key)
    env.update({'APPDATA': str(home / 'appdata'), 'LOCALAPPDATA': str(home / 'localappdata'),
                'XDG_CONFIG_HOME': str(home / 'config'), 'NO_PROXY': '127.0.0.1,localhost,::1'})
    return env


def signed_out(binary):
    work = OUT / f'acp-signed-out-{time.time_ns()}'
    home, workspace = work / 'home', work / 'workspace'
    workspace.mkdir(parents=True)
    env = private_env(home, 1)
    (home / '.nur' / 'config.toml').write_text(
        'provider = "openai"\nmodel = "gpt-4o"\n[auth]\nimport_fallback = false\n', encoding='utf-8')
    proc = spawn_process([str(binary), 'acp'], cwd=workspace, env=env, stdin=subprocess.PIPE,
                         stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                         encoding='utf-8', start_new_session=os.name != 'nt')
    incoming = queue.Queue()
    def read():
        for line in proc.stdout:
            incoming.put(json.loads(line))
        incoming.put({'eof': True})
    threading.Thread(target=read, daemon=True).start()
    def request(req_id, method, params):
        proc.stdin.write(json.dumps({'jsonrpc': '2.0', 'id': req_id, 'method': method, 'params': params}) + '\n')
        proc.stdin.flush()
        while True:
            msg = incoming.get(timeout=45)
            assert not msg.get('eof'), 'signed-out ACP exited before answering'
            if msg.get('id') == req_id:
                return msg
    try:
        assert 'result' in request(1, 'initialize', {'protocolVersion': 1, 'clientCapabilities': {}})
        # The chat opens signed out so /login can run in it; its turns ask for sign-in.
        session = request(2, 'session/new', {'cwd': str(workspace), 'mcpServers': []})['result']['sessionId']
        result = request(3, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': 'hi'}]})
        assert result.get('error', {}).get('code') == -32000, result
        print('PASS acp-signed-out-auth-required')
    finally:
        stop_tree(proc)


def auto_mode(binary):
    work = OUT / f'acp-auto-mode-{time.time_ns()}'
    home, workspace = work / 'home', work / 'workspace'
    workspace.mkdir(parents=True)
    state = State([
        {'tool_calls': [{'name': 'write_file', 'arguments': {'path': 'auto.txt', 'contents': 'auto mode works'}}]},
        {'text': 'Done.'},
    ], work / 'requests.jsonl')
    server = LoopbackHTTPServer(('127.0.0.1', 0), make_handler(state))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    env = private_env(home, server.server_port)
    with (home / '.nur' / 'config.toml').open('a', encoding='utf-8') as config:
        config.write('\n[sandbox]\nmode = "off"\n')
    proc = spawn_process([str(binary), 'acp', '--yes'], cwd=workspace, env=env,
                         stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                         text=True, encoding='utf-8', start_new_session=os.name != 'nt')
    incoming = queue.Queue()
    def read():
        for line in proc.stdout:
            incoming.put(json.loads(line))
        incoming.put({'eof': True})
    threading.Thread(target=read, daemon=True).start()
    updates = []
    permissions = []
    def request(req_id, method, params):
        proc.stdin.write(json.dumps({'jsonrpc': '2.0', 'id': req_id, 'method': method, 'params': params}) + '\n')
        proc.stdin.flush()
        while True:
            msg = incoming.get(timeout=45)
            assert not msg.get('eof'), 'ACP auto-mode process exited'
            if msg.get('method') == 'session/update':
                updates.append(msg)
            elif msg.get('method') == 'session/request_permission':
                permissions.append(msg)
                proc.stdin.write(json.dumps({'jsonrpc': '2.0', 'id': msg['id'],
                                             'result': {'outcome': {'outcome': 'cancelled'}}}) + '\n')
                proc.stdin.flush()
            if msg.get('id') == req_id:
                assert 'error' not in msg, msg
                return msg['result']
    try:
        request(1, 'initialize', {'protocolVersion': 1, 'clientCapabilities': {}})
        session = request(2, 'session/new', {'cwd': str(workspace), 'mcpServers': []})['sessionId']
        request(3, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/mode'}]})
        assert 'mode · auto' in json.dumps(updates, ensure_ascii=False).lower(), 'ACP ignored --yes'
        request(4, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': 'Write the requested file'}]})
        assert not permissions, 'ACP asked for approval in auto mode'
        assert (workspace / 'auto.txt').read_text(encoding='utf-8') == 'auto mode works', 'auto mode did not execute the write'
        print('PASS acp-auto-launch-mode')
    finally:
        stop_tree(proc)
        server.shutdown()
        server.server_close()


def run(binary):
    work = OUT / f'acp-skill-{time.time_ns()}'
    home, workspace = work / 'home', work / 'workspace'
    workspace.mkdir(parents=True)
    state = State([{'text': 'Skill turn complete.'}, {'text': 'Sticky turn complete.'},
                   {'text': 'Selected skill complete.'}], work / 'requests.jsonl')
    jev_requests = []
    class Handler(make_handler(state)):
        def do_POST(self):
            if self.path.rstrip('/') == '/v1/systemone':
                request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
                jev_requests.append(request)
                answers = {key: {'type': 'noul', 'noul': 0.95} for key in request['questions']}
                self._json(200, {'model': 'jev-test', 'answers': answers})
            else:
                super().do_POST()
    server = LoopbackHTTPServer(('127.0.0.1', 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    env = private_env(home, server.server_port)
    with (home / '.nur' / 'config.toml').open('a', encoding='utf-8') as config:
        config.write(f'\n[typesafe]\nbase_url = "http://127.0.0.1:{server.server_port}/v1/systemone"\nenabled = true # Keep Jev comment.\n')
    skill = home / '.nur' / 'skills' / 'acp-proof' / 'SKILL.md'
    skill.parent.mkdir(parents=True)
    skill.write_text('---\nname: acp-proof\ndescription: ACP skill test\n---\n\nFollow ACP_SKILL_PROOF_6742.\n', encoding='utf-8')
    advertised = home / '.nur' / 'skills' / 'adhd' / 'SKILL.md'
    advertised.parent.mkdir(parents=True)
    advertised.write_text('---\nname: adhd\ndescription: Installed palette skill\n---\n\nFollow SELECTED_ADHD_PROOF_2891.\n', encoding='utf-8')
    project_skill = workspace / '.nur' / 'skills' / 'project-proof' / 'SKILL.md'
    project_skill.parent.mkdir(parents=True)
    project_skill.write_text('---\nname: project-proof\ndescription: Project trust test\n---\n\nFollow PROJECT_SKILL_PROOF_9031.\n', encoding='utf-8')
    proc = spawn_process([str(binary), 'acp'], cwd=workspace, env=env, stdin=subprocess.PIPE,
                         stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                         encoding='utf-8', start_new_session=os.name != 'nt')
    incoming = queue.Queue()
    def read():
        for line in proc.stdout:
            incoming.put(json.loads(line))
        incoming.put({'eof': True})
    threading.Thread(target=read, daemon=True).start()
    def request(req_id, method, params):
        proc.stdin.write(json.dumps({'jsonrpc': '2.0', 'id': req_id, 'method': method, 'params': params}) + '\n')
        proc.stdin.flush()
    updates = []
    def response(req_id, allow_error=False):
        deadline = time.monotonic() + 45
        while time.monotonic() < deadline:
            msg = incoming.get(timeout=max(.1, deadline - time.monotonic()))
            assert not msg.get('eof'), 'ACP process exited'
            if msg.get('method') == 'session/update':
                updates.append(msg)
            if msg.get('id') == req_id:
                if allow_error:
                    return msg
                assert 'error' not in msg, msg
                return msg['result']
        raise AssertionError('ACP response timed out')
    try:
        request(1, 'initialize', {'protocolVersion': 1, 'clientCapabilities': {}})
        assert response(1).get('_meta', {}).get('nur', {}).get('selectedSkills') is True
        request(2, 'session/new', {'cwd': str(workspace), 'mcpServers': []})
        session = response(2)['sessionId']
        config_path = home / '.nur' / 'config.toml'
        before, header, tail = config_path.read_text(encoding='utf-8').partition('[typesafe]')
        assert header, 'typesafe configuration was not created'
        section, next_header, rest = tail.partition('\n[')
        section, count = re.subn(r'(?m)^([ \t]*enabled[ \t]*=[ \t]*(?:true|false))[^\r\n]*$',
                                 r'\1 # Keep Jev comment.', section, count=1)
        assert count == 1, 'typesafe enabled setting was not created'
        config_path.write_text(before + header + section + next_header + rest +
                               '\n# Keep this user comment.\n[custom_user_settings]\nuntouched = "keep-me"\n',
                               encoding='utf-8')
        for req_id, command, expected in [(20, '/mode', 'manual'), (21, '/plan', 'plan'),
                                           (22, '/mode auto', 'auto'), (23, '/manual', 'manual')]:
            start = len(updates)
            request(req_id, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': command}]})
            assert response(req_id)['stopReason'] == 'end_turn'
            text = json.dumps(updates[start:]).lower()
            assert 'mode' in text and expected in text, f'{command} did not report {expected} mode'
        start = len(updates)
        request(24, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/pwd'}]})
        assert response(24)['stopReason'] == 'end_turn'
        assert any(str(workspace).lower() in str(update.get('params', {}).get('update', {}).get('content', {}).get('text', '')).lower() for update in updates[start:]), '/pwd reported the wrong workspace'
        for req_id, command, expected in [(33, '/help', '/provider'), (34, '/status', 'vllm'), (35, '/usage', 'tokens')]:
            start = len(updates)
            request(req_id, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': command}]})
            assert response(req_id)['stopReason'] == 'end_turn'
            assert expected in json.dumps(updates[start:]).lower(), f'{command} did not report {expected}'
        request(36, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/login'}]})
        assert response(36, allow_error=True).get('error', {}).get('code') == -32000, '/login did not offer sign-in'
        start = len(updates)
        request(48, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/theme'}]})
        assert response(48)['stopReason'] == 'end_turn'
        assert 'terminal interface' in json.dumps(updates[start:]).lower(), 'unsupported command did not explain its terminal fallback'
        assert not (work / 'requests.jsonl').exists(), 'unsupported TUI command was sent to the model'
        start = len(updates)
        request(41, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/effort low'}]})
        assert response(41)['stopReason'] == 'end_turn'
        assert 'reasoning effort: low' in json.dumps(updates[start:]).lower(), '/effort did not report its new level'
        assert tomllib.loads(config_path.read_text(encoding='utf-8'))['reasoning_effort'] == 'low', '/effort did not persist'
        for req_id, command in [(49, '/turns 7'), (50, '/budget cost 0.25'),
                                (51, '/budget tokens 500'), (52, '/budget save')]:
            request(req_id, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': command}]})
            assert response(req_id)['stopReason'] == 'end_turn'
        saved_budget = tomllib.loads(config_path.read_text(encoding='utf-8'))
        assert (saved_budget['max_turns'], saved_budget['max_session_cost_usd'], saved_budget['max_session_tokens']) == (7, 0.25, 500)
        assert saved_budget['custom_user_settings']['untouched'] == 'keep-me', '/budget save removed another setting'
        for req_id, command in [(53, '/budget clear'), (54, '/budget save')]:
            request(req_id, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': command}]})
            assert response(req_id)['stopReason'] == 'end_turn'
        cleared_budget = tomllib.loads(config_path.read_text(encoding='utf-8'))
        assert cleared_budget['max_turns'] == 0 and 'max_session_cost_usd' not in cleared_budget and 'max_session_tokens' not in cleared_budget
        (home / '.nur' / 'memory.md').write_text('isolated memory marker', encoding='utf-8')
        for req_id, command, expected in [(42, '/todos', 'todos'), (43, '/memory', 'isolated memory marker'),
                                           (44, '/context', 'context window'), (46, '/hooks', 'hooks inactive')]:
            start = len(updates)
            request(req_id, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': command}]})
            assert response(req_id)['stopReason'] == 'end_turn'
            assert expected in json.dumps(updates[start:]).lower(), f'{command} did not return its local result'
        for req_id, command, enabled in [(25, '/jev off', False), (26, '/jev on', True)]:
            start = len(updates)
            request(req_id, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': command}]})
            assert response(req_id)['stopReason'] == 'end_turn'
            assert f'enabled={str(enabled).lower()}' in json.dumps(updates[start:]).lower(), f'{command} did not report its result'
            config = tomllib.loads((home / '.nur' / 'config.toml').read_text(encoding='utf-8'))
            assert config['typesafe']['enabled'] is enabled, f'{command} did not save the setting'
            assert config['provider'] == 'vllm' and config['model'] == 'e2e-model', 'Jev changed the active provider or model'
            assert config['custom_user_settings']['untouched'] == 'keep-me', 'Jev removed another setting'
            assert '# Keep this user comment.' in (home / '.nur' / 'config.toml').read_text(encoding='utf-8'), 'Jev removed a user comment'
            assert '# Keep Jev comment.' in (home / '.nur' / 'config.toml').read_text(encoding='utf-8'), 'Jev removed the setting comment'
        start = len(updates)
        request(45, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/compact'}]})
        assert response(45)['stopReason'] == 'end_turn'
        assert '[compact:' in json.dumps(updates[start:]).lower(), '/compact did not invoke Nur compaction'
        for req_id, command, expected in [(37, '/jev use --hosted', ''),
                                          (38, f'/jev use --url http://127.0.0.1:{server.server_port}/v1/systemone', f'http://127.0.0.1:{server.server_port}/v1/systemone')]:
            request(req_id, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': command}]})
            assert response(req_id)['stopReason'] == 'end_turn'
            saved = tomllib.loads(config_path.read_text(encoding='utf-8'))
            assert saved['typesafe']['base_url'] == expected, 'Jev route was not saved'
            assert saved['custom_user_settings']['untouched'] == 'keep-me' and '# Keep Jev comment.' in config_path.read_text(encoding='utf-8'), 'Jev route damaged unrelated settings'
        before_invalid = config_path.read_text(encoding='utf-8')
        request(39, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/jev use --url http://example.com/v1/systemone'}]})
        assert response(39)['stopReason'] == 'end_turn'
        assert config_path.read_text(encoding='utf-8') == before_invalid, 'unsafe Jev endpoint changed configuration'
        request(27, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/jev ask Is the test isolated?'}]})
        assert response(27)['stopReason'] == 'end_turn'
        assert jev_requests and 'Is the test isolated?' in json.dumps(jev_requests[-1]), '/jev ask did not reach the configured engine'
        clean_config = config_path.read_text(encoding='utf-8')
        before_typesafe, section = clean_config.split('[typesafe]\n', 1)
        section = section.replace('api_key = ""', 'api_key = "test-only-legacy-key"', 1)
        legacy_config = before_typesafe + '[typesafe]\n' + section
        config_path.write_text(legacy_config, encoding='utf-8')
        start = len(updates)
        request(40, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/jev use --hosted'}]})
        assert response(40)['stopReason'] == 'end_turn'
        assert config_path.read_text(encoding='utf-8') == legacy_config, 'legacy Jev key or route was changed'
        assert 'test-only-legacy-key' not in json.dumps(updates[start:]), 'legacy key appeared in chat'
        assert 'legacy' in json.dumps(updates[start:]).lower(), 'legacy key fallback was not explained'
        config_path.write_text(clean_config, encoding='utf-8')
        count = len(jev_requests)
        start = len(updates)
        request(32, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/jev login example'}]})
        assert response(32)['stopReason'] == 'end_turn'
        assert len(jev_requests) == count, 'a Jev management command was sent as a judgment'
        assert 'terminal' in json.dumps(updates[start:]).lower(), 'Jev login did not explain its secure input path'
        request(28, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/jev off'}]})
        assert response(28)['stopReason'] == 'end_turn'
        request(3, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/acp-proof check the result'}]})
        assert response(3)['stopReason'] == 'end_turn'
        session_path = home / '.nur' / 'sessions' / f'{session}.json'
        before_fresh = json.loads(session_path.read_text(encoding='utf-8'))
        start = len(updates)
        request(47, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/fresh'}]})
        assert response(47)['stopReason'] == 'end_turn'
        assert 'fresh provider session' in json.dumps(updates[start:]).lower(), '/fresh did not renew the provider session'
        saved_session = json.loads(session_path.read_text(encoding='utf-8'))
        assert saved_session.get('provider_session') and saved_session['provider_session'] != session, '/fresh did not save the new provider affinity'
        assert saved_session['messages'] == before_fresh['messages'] and saved_session['input_items'] == before_fresh['input_items'], '/fresh changed the conversation'
        requests = (work / 'requests.jsonl').read_text(encoding='utf-8')
        assert 'ACP_SKILL_PROOF_6742' in requests, 'explicit slash skill body never reached the provider'
        assert any(command.get('name') == 'acp-proof' and command.get('_meta', {}).get('nur', {}).get('kind') == 'skill' for update in updates for command in update.get('params', {}).get('update', {}).get('availableCommands', [])), 'skill missing from ACP commands'
        commands = {command.get('name') for update in updates for command in update.get('params', {}).get('update', {}).get('availableCommands', [])}
        assert {'mode', 'plan', 'manual', 'auto', 'pwd', 'jev', 'typesafe', 'effort', 'todos', 'memory', 'hooks', 'context', 'compact', 'fresh', 'budget', 'turns'} <= commands, 'session commands missing from ACP palette'
        assert any(command.get('name') == 'adhd' and command.get('_meta', {}).get('nur', {}).get('path') == str(advertised) for update in updates for command in update.get('params', {}).get('update', {}).get('availableCommands', [])), 'installed palette skill or its selection path was omitted'
        request(4, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/acp-proof'}]})
        assert response(4)['stopReason'] == 'end_turn'
        request(5, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': 'Continue'}]})
        assert response(5)['stopReason'] == 'end_turn'
        requests = [json.loads(line) for line in (work / 'requests.jsonl').read_text(encoding='utf-8').splitlines()]
        assert 'ACP_SKILL_PROOF_6742' in json.dumps(requests[-1]), 'sticky slash skill body never reached the provider'
        request(6, 'session/prompt', {'sessionId': session, 'prompt': [
            {'type': 'text', 'text': 'Use /adhd for this request'},
            {'type': 'resource_link', 'name': 'adhd', 'uri': 'nur-skill:adhd',
             '_meta': {'nur': {'kind': 'skill', 'path': str(advertised)}}}]})
        assert response(6)['stopReason'] == 'end_turn'
        requests = [json.loads(line) for line in (work / 'requests.jsonl').read_text(encoding='utf-8').splitlines()]
        assert 'SELECTED_ADHD_PROOF_2891' in json.dumps(requests[-1]), 'selected mid-message skill never reached the provider'
        request(7, 'session/prompt', {'sessionId': session, 'prompt': [
            {'type': 'text', 'text': 'Use /adhd'},
            {'type': 'resource_link', 'name': 'adhd', 'uri': 'nur-skill:adhd',
             '_meta': {'nur': {'kind': 'skill', 'path': str(workspace / 'untrusted' / 'SKILL.md')}}}]})
        assert response(7, allow_error=True).get('error', {}).get('code') == -32602, 'untrusted skill path accepted'
        assert 'project-proof' not in commands, 'untrusted project skill was advertised'
        request(30, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/skills trust'}]})
        assert response(30)['stopReason'] == 'end_turn'
        assert any(command.get('name') == 'project-proof' for update in updates for command in update.get('params', {}).get('update', {}).get('availableCommands', [])), 'trusted skill did not appear without restarting'
        state.replies.append({'text': 'Trusted skill complete.'})
        request(31, 'session/prompt', {'sessionId': session, 'prompt': [{'type': 'text', 'text': '/project-proof inspect'}]})
        assert response(31)['stopReason'] == 'end_turn'
        assert 'PROJECT_SKILL_PROOF_9031' in (work / 'requests.jsonl').read_text(encoding='utf-8')
        print('PASS acp-commands-jev-and-skills')
    finally:
        stop_tree(proc)
        server.shutdown()
        server.server_close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--bin')
    binary = find_binary(parser.parse_args().bin)
    signed_out(binary)
    auto_mode(binary)
    run(binary)
