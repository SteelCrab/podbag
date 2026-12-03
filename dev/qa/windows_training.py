"""Do every Podbag Training course on Windows, step by step, in one of its three interfaces.

    python dev/qa/windows_training.py --track cli|tui|desktop --evidence DIR [--lessons a,b]
    python dev/qa/windows_training.py --install-docker-cli

The installed podbag.exe starts each course in its WSL2 distribution. The driver types the
step's command in the training shell, presses the TUI's keys, or clicks Podbag Desktop's
buttons (found with Windows OCR). After each input it asks the practice engine for the
course's current step, as Desktop does: a step passes when the course moved to the next one.
Every step is a line of DIR/TRACK/steps.jsonl; DIR/TRACK/summary.json has each course's
first failure. dev/qa/windows_training_report.py joins the tracks.

It needs Windows with WSL2, the installed Podbag Desktop package, and Python with pywinpty
and pyte. The courses' `docker` steps need a Docker CLI in Podbag's distribution:
--install-docker-cli copies one there.
"""

import argparse
import difflib
import hashlib
import json
import os
import re
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
PODBAG = Path(os.environ.get('QA_PODBAG') or r'C:\Program Files\Podbag Desktop\podbag.exe')
DESKTOP = PODBAG.with_name('podbag-desktop.exe')
CATALOG = os.environ.get('QA_TRAINING_CATALOG') or 'https://podbag.dev/training/catalog.json'
UI_DIR = Path(os.environ.get('PODBAG_UI_DIR') or Path(os.environ.get('LOCALAPPDATA', '.')) / 'podbag')
LIBRARY = UI_DIR / 'tutorials'
POINTER = LIBRARY / 'active-course-session'
ENGINE = ['wsl.exe', '-d', 'podbag', '--exec', '/usr/local/bin/podbag']
PROMPT = 'training $'
DOCKER_CLI_IMAGES = ('mirror.gcr.io/library/docker:28.5.2-cli', 'docker.io/library/docker:28.5.2-cli')
COLS, ROWS = 140, 44
# What a registry answers when it limits pulls: the runner's network, not Podbag.
LIMITED = ('toomanyrequests', 'Too Many Requests', 'rate limit')
# The UI action of a step that has no module `ui`: its check names it.
CHECK_ACTIONS = {
    'desktop-ports': 'ports', 'desktop-browser': 'open-web', 'desktop-inspect-exited': 'inspect-failed',
    'desktop-stop': 'stop', 'desktop-inspect-volume': 'inspect', 'desktop-delete-volume': 'remove-volume',
}
ESCAPES = re.compile(r'\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_]|[\x00-\x08\x0b\x0c\x0e-\x1f]')
OTHER_SCREEN = re.compile(r'\x1b\[\?(?:1049|1047|47)([hl])')


class StepFailed(Exception):
    """A step did not pass. `source` is `driver` when the driver could not do its part."""

    def __init__(self, reason, source='unclassified'):
        super().__init__(reason)
        self.source = source


def wsl_path(path):
    path = str(path)
    return f'/mnt/{path[0].lower()}{path[2:].replace(chr(92), "/")}'


def fetch(url):
    for attempt in range(4):
        try:
            request = urllib.request.Request(url, headers={'User-Agent': 'podbag-qa'})
            with urllib.request.urlopen(request, timeout=30) as response:
                return response.read()
        except OSError:
            if attempt == 3:
                raise
            time.sleep(5 * (attempt + 1))


def courses(folder, only):
    """The catalog's course modules, saved to FOLDER: [(id, file, package)]."""
    folder.mkdir(parents=True, exist_ok=True)
    catalog = json.loads(fetch(CATALOG))
    found = []
    for entry in catalog['modules']:
        data = fetch(CATALOG.rsplit('/', 1)[0] + '/' + entry['file'])
        if hashlib.sha256(data).hexdigest() != entry['sha256']:
            raise SystemExit(f'{entry["id"]}: the module file does not match the catalog')
        package = json.loads(data)
        if not package['format'].startswith('podbag-course-'):
            continue
        file = folder / f'{entry["id"]}.podbag'
        file.write_bytes(data)
        found.append((entry['id'], file, package))
    unknown = set(only) - {course[0] for course in found}
    if unknown:
        raise SystemExit(f'Not a course in the catalog: {sorted(unknown)}')
    return [course for course in found if not only or course[0] in only]


def view():
    """The practice engine's view of the session: its current step and objects, or None."""
    for attempt in range(3):
        result = subprocess.run(
            [*ENGINE, 'lab', 'desktop-view', '--course', wsl_path(LIBRARY), 'status'],
            capture_output=True, timeout=60,
        )
        text = result.stdout.decode('utf-8', 'replace').strip()
        if result.returncode == 0 and text:
            return json.loads(text)
        time.sleep(1)
    raise StepFailed(f'The practice engine did not report the course: {result.stderr.decode("utf-8", "replace").strip()}')


def state_of(snapshot, name):
    for row in (snapshot or {}).get('containers') or []:
        if any(n.lstrip('/') == name for n in row.get('Names') or []):
            return row.get('State')
    return None


class Terminal:
    """The course's terminal: podbag.exe in a Windows pseudoconsole, and what it shows."""

    def __init__(self, arguments, log):
        import pyte
        from winpty import PtyProcess

        self.screens = {False: pyte.Screen(COLS, ROWS), True: pyte.Screen(COLS, ROWS)}
        self.streams = {other: pyte.Stream(screen) for other, screen in self.screens.items()}
        self.other = False
        self.held = ''
        self.text = ''
        self.log = open(log, 'w', encoding='utf-8', newline='')
        self.process = PtyProcess.spawn([str(PODBAG), *arguments], dimensions=(ROWS, COLS), env=dict(os.environ))
        self.process.fileobj.settimeout(0.3)
        self.ended = False
        # The pseudoconsole passes a program's questions to its terminal (where is the
        # cursor, what are you): the TUI waits for the answers when it takes the screen back.
        for screen in self.screens.values():
            screen.write_process_input = self.process.write

    def feed(self, data):
        self.log.write(data)
        self.log.flush()
        self.text = (self.text + ESCAPES.sub('', data).replace('\r', ''))[-200_000:]
        data = self.held + data
        self.held = ''
        cut = data.rfind('\x1b')
        if cut != -1 and re.fullmatch(r'\x1b(\[(\?\d*)?)?', data[cut:]):
            self.held, data = data[cut:], data[:cut]
        at = 0
        for switch in OTHER_SCREEN.finditer(data):
            self.streams[self.other].feed(data[at:switch.start()])
            entering = switch.group(1) == 'h'
            if entering and not self.other:
                self.screens[True].reset()
            self.other = entering
            at = switch.end()
        self.streams[self.other].feed(data[at:])

    def pump(self, seconds=0.3):
        """Read what the terminal printed during SECONDS."""
        end = time.monotonic() + seconds
        while not self.ended:
            try:
                self.feed(self.process.read(65536))
            except TimeoutError:
                pass
            except EOFError:
                self.ended = True
            except (OSError, UnicodeDecodeError):
                if not self.process.isalive():
                    self.ended = True
            if time.monotonic() >= end:
                break
        if self.ended:
            time.sleep(max(0, min(seconds, end - time.monotonic())))

    def shown(self):
        return '\n'.join(line.rstrip() for line in self.screens[self.other].display)

    def at_prompt(self):
        """The cursor waits right after the training prompt."""
        screen = self.screens[self.other]
        return screen.cursor.x == len(PROMPT) + 1 and screen.display[screen.cursor.y].startswith(PROMPT)

    def wait(self, ready, seconds, what):
        end = time.monotonic() + seconds
        while True:
            self.pump(0.3)
            if ready():
                return
            if self.ended or not self.process.isalive():
                raise StepFailed(f'The terminal closed before {what}')
            if time.monotonic() >= end:
                raise StepFailed(f'The terminal did not show {what} in {seconds} s', 'driver')

    def wait_prompt(self, seconds=60):
        self.wait(self.at_prompt, seconds, 'the training prompt')

    def wait_screen(self, word, seconds=60):
        self.wait(lambda: word in self.shown(), seconds, repr(word))

    def write(self, text):
        self.process.write(text)

    def key(self, key, pause=0.35):
        self.write(key)
        self.pump(0.6 if key == '\x1b' else pause)

    def line(self, text):
        self.write(text + '\r')

    def run(self, command, seconds=300):
        """Type COMMAND at the training prompt and wait until the prompt is back."""
        self.wait_prompt(30)
        before = len(self.text)
        self.line(command)
        end = time.monotonic() + 15
        while len(self.text) == before and time.monotonic() < end:
            self.pump(0.2)
        quiet = time.monotonic()
        size = len(self.text)
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            self.pump(0.3)
            if len(self.text) != size:
                size, quiet = len(self.text), time.monotonic()
            if self.ended or not self.process.isalive():
                raise StepFailed('The terminal closed while the command ran')
            if self.at_prompt() and time.monotonic() - quiet > 0.8:
                return self.text[before:]
        raise StepFailed(f'The command did not return in {seconds} s')

    def finish(self, seconds=150):
        """Wait until podbag.exe ends; its exit code."""
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            self.pump(0.3)
            if not self.process.isalive():
                self.pump(0.5)
                return self.process.exitstatus
        raise StepFailed(f'The practice session did not end in {seconds} s')

    def close(self):
        try:
            self.process.close(force=True)
        except Exception:  # noqa: BLE001 - a dead pseudoconsole is closed already
            pass
        self.log.close()


def tui_do(terminal, action, name, snapshot, command):
    """Press the TUI's keys for ACTION on NAME."""
    terminal.key('\x1b')
    if action == 'pull':
        terminal.key('2')
        terminal.key('p')
        terminal.wait_screen('Pull image', 20)
        terminal.write(name)
        terminal.pump(1.0)
        terminal.key('\r')
        return
    if action == 'create-volume':
        terminal.key('3')
        terminal.key('v')
        terminal.wait_screen('Create volume', 20)
        terminal.write(name)
        terminal.pump(0.5)
        terminal.key('\r')
        return
    volumes = {row.get('Name') for row in snapshot.get('volumes') or []}
    if action in ('remove-volume', 'inspect-volume') or (
        action == 'inspect' and (name in volumes or 'volume inspect' in (command or ''))
    ):
        tab = '3'
    elif action == 'remove-image':
        tab = '2'
    elif action == 'remove-network' or (action == 'inspect' and 'network inspect' in (command or '')):
        tab = '4'
    else:
        tab = '1'
    # An image row is its whole name; the last part finds it, whatever registry it shows.
    needle = name.rsplit('/', 1)[-1] if tab == '2' and name.startswith('docker.io/') else name
    terminal.key(tab)
    terminal.key('\x1b')
    terminal.key('/')
    terminal.write(needle)
    terminal.pump(0.6)
    terminal.key('\r')
    terminal.wait_screen(f'Search: {needle}', 20)
    key = {
        'start': 's', 'stop': 'x', 'restart': 'r', 'pause': 'p', 'resume': 'p', 'logs': 'l',
        'inspect': 'i', 'inspect-volume': 'i', 'inspect-failed': 'i', 'ports': 'i', 'open-web': 'o',
        'remove': 'd', 'remove-image': 'd', 'remove-volume': 'd', 'remove-network': 'd',
    }.get(action)
    if not key:
        raise StepFailed(f'The driver has no TUI key for {action}', 'driver')
    terminal.key(key)
    if key == 'd':
        terminal.pump(0.5)
        terminal.key('y')


class Screen:
    """Windows OCR and mouse clicks, through dev/qa/windows-screen.ps1."""

    def __init__(self, folder):
        self.folder = folder
        self.count = 0
        self.width = 0
        self.files = []
        self.errors = open(folder / 'screen-service.log', 'w', encoding='utf-8')
        self.service = subprocess.Popen(
            ['powershell.exe', '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', str(HERE / 'windows-screen.ps1')],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.errors,
            text=True, encoding='utf-8', errors='replace',
        )

    def ask(self, **request):
        self.service.stdin.write(json.dumps(request) + '\n')
        self.service.stdin.flush()
        line = self.service.stdout.readline()
        if not line:
            raise StepFailed('The screen service stopped', 'driver')
        reply = json.loads(line)
        if not reply.get('ok'):
            raise StepFailed(f'The screen service failed: {reply.get("error")}', 'driver')
        return reply

    def frame(self, label):
        """A picture of the screen, taken with the pointer on the title bar."""
        self.count += 1
        file = self.folder / f'{self.count:04}-{label}.png'
        if self.width:
            self.ask(do='move', x=self.width // 2, y=8)
            time.sleep(0.35)
        reply = self.ask(do='frame', file=str(file))
        self.width = reply['width']
        self.files.append(file)
        return Frame(reply.get('words') or [], file, reply['width'], reply['height'])

    def keep(self, *kept):
        """Delete the pictures taken since the last call, except KEPT."""
        for file in self.files:
            if file not in kept:
                file.unlink(missing_ok=True)
        self.files = []

    def click(self, point):
        self.ask(do='click', x=int(point[0]), y=int(point[1]))

    def show(self, pid):
        return self.ask(do='show', pid=pid)

    def close(self):
        try:
            self.ask(do='quit')
        except Exception:  # noqa: BLE001
            self.service.kill()
        self.errors.close()


def plain(text):
    """TEXT as OCR can be trusted to read it: letters and digits, with the letters it takes
    for digits (l and I for 1, O for 0) made the same."""
    return re.sub(r'[^a-z0-9]', '', text.lower()).translate(str.maketrans('lio', '110'))


def alike(read, wanted):
    """OCR read WANTED: the same letters, or nearly (l for 1, a lost hyphen)."""
    read, wanted = plain(read), plain(wanted)
    if read == wanted:
        return True
    return len(wanted) >= 7 and len(read) == len(wanted) and difflib.SequenceMatcher(None, read, wanted).ratio() >= 0.86


class Frame:
    """One picture of the screen: its words, each with its line and place."""

    def __init__(self, words, file, width, height):
        self.words = [w for w in words if plain(w['t']) or w['t'].strip()]
        self.file = file
        self.width, self.height = width, height

    def text(self, left=0):
        lines = {}
        for word in self.words:
            if word['x'] >= left:
                lines.setdefault(word['l'], []).append(word['t'])
        return '\n'.join(' '.join(words) for _, words in sorted(lines.items()))

    def find(self, phrase, left=0, right=None, top=0):
        """The places of PHRASE on one line: [(x, y, first word)]. OCR may split a name at
        its hyphen or join two words, so runs of words are compared as one text."""
        right = self.width if right is None else right
        longest = len(phrase.split()) + 2
        found = []
        for i, word in enumerate(self.words):
            for n in range(1, longest + 1):
                run = self.words[i:i + n]
                if len(run) < n or run[-1]['l'] != word['l']:
                    break
                if not alike(''.join(w['t'] for w in run), phrase):
                    continue
                x0, x1 = run[0]['x'], run[-1]['x'] + run[-1]['w']
                y = sum(w['y'] + w['h'] / 2 for w in run) / n
                if left <= x0 and x1 <= right and y >= top:
                    found.append(((x0 + x1) / 2, y, word))
                break
        return found


class Desktop:
    """Podbag Desktop, as installed: its window, read by OCR and clicked with the mouse."""

    def __init__(self, folder):
        self.screen = Screen(folder)
        settings = Path(os.environ['APPDATA']) / 'io.github.steelcrab.podbag'
        settings.mkdir(parents=True, exist_ok=True)
        (settings / 'settings.json').write_text('{"language":"en","cliNoticeDismissed":true,"compressionPromptSeen":true}')
        self.app = subprocess.Popen([str(DESKTOP)], env=dict(os.environ, PODBAG_NO_UPDATE_CHECK='1'))
        self.split = 0
        self.pressed = None
        end = time.monotonic() + 150
        while True:
            time.sleep(2)
            if self.app.poll() is not None:
                raise SystemExit(f'Podbag Desktop exited with {self.app.returncode}')
            try:
                self.screen.show(self.app.pid)
                frame = self.settled('start')
            except StepFailed as error:
                print(f'Waiting for Podbag Desktop: {error}', flush=True)
                frame = None
            if frame and frame.find('Training') and (frame.find('Containers') or frame.find('Settings')):
                break
            if time.monotonic() > end:
                raise SystemExit('Podbag Desktop did not show its workspace')
        # The sidebar ends a little right of its longest label.
        nav = min(frame.find('Training'), key=lambda place: place[2]['x'])[2]
        self.split = nav['x'] + 172
        self.screen.keep()
        print(f'Podbag Desktop is open: {frame.width}x{frame.height}, content from x={self.split}', flush=True)

    def settled(self, label):
        """A frame with no first-launch question over the window."""
        for _ in range(6):
            frame = self.screen.frame(label)
            text = frame.text()
            if 'Star podbag' in text and frame.find('Skip'):
                self.screen.click(frame.find('Skip')[0])
            elif 'Save disk space' in text and frame.find('Not now'):
                self.screen.click(frame.find('Not now')[0])
            else:
                return frame
            time.sleep(1.5)
        return frame

    def front(self):
        subprocess.run(['taskkill', '/F', '/T', '/IM', 'msedge.exe'], capture_output=True)
        subprocess.run(['taskkill', '/F', '/T', '/IM', 'chrome.exe'], capture_output=True)
        self.screen.show(self.app.pid)

    def page(self, volumes, label):
        """Open the practice page from the sidebar; its frame."""
        title = 'Practice volumes' if volumes else 'Practice containers'
        for attempt in range(5):
            frame = self.settled(label)
            if frame.find(title, left=self.split):
                return frame
            items = sorted(frame.find('Practice', right=self.split), key=lambda place: place[1])
            if len(items) >= 2:
                self.screen.click(items[1 if volumes else 0])
            elif frame.find('Training', right=self.split):
                self.screen.click(frame.find('Training', right=self.split)[0])
            else:
                self.screen.show(self.app.pid)
            time.sleep(1.6)
        raise StepFailed(f'The driver did not reach the {title} page', 'driver')

    def press(self, volumes, label, target, what, tries=8):
        """Click TARGET on the practice page. The page follows the session a moment later,
        so look again when it is not there yet."""
        for _ in range(tries):
            frame = self.page(volumes, label)
            places = frame.find(target, left=self.split)
            if places:
                # The page's title is the top line; a button is below it.
                self.pressed = frame.file
                self.screen.click(max(places, key=lambda place: place[1]))
                return True
            time.sleep(1.5)
        if tries > 2:
            read = frame.text(self.split)[-300:].replace('\n', ' / ')
            raise StepFailed(f'The driver did not find {what} on the page. It read: {read}', 'driver')
        return False

    def confirm(self, label):
        """Answer the question a removal asks."""
        for _ in range(8):
            time.sleep(0.8)
            frame = self.screen.frame(f'{label}-confirm')
            cancel = frame.find('Cancel')
            if not cancel:
                continue
            x, y, word = cancel[-1]
            yes = [p for p in frame.find('Remove') + frame.find('Clean up') if abs(p[1] - y) < 14 and p[0] > x]
            self.screen.click(yes[0] if yes else (word['x'] + word['w'] + 70, y))
            return
        raise StepFailed('The driver did not see the confirmation', 'driver')

    def do(self, action, name, snapshot, command, label):
        """Click what ACTION on NAME needs on the practice pages."""
        self.front()
        volume_names = {row.get('Name') for row in snapshot.get('volumes') or []}
        on_volumes = action in ('create-volume', 'remove-volume') or (
            action == 'inspect' and (name in volume_names or 'volume inspect' in (command or ''))
        )
        buttons = {
            'pull': 'Pull', 'remove-image': 'Remove image', 'create-volume': 'Create volume',
            'remove-network': 'Remove network', 'prune': 'Clean up',
            'start': 'Start', 'stop': 'Stop', 'restart': 'Restart', 'pause': 'Pause', 'resume': 'Resume',
            'remove': 'Remove', 'remove-volume': 'Remove', 'logs': 'Logs',
        }
        if action in buttons:
            self.press(on_volumes, label, buttons[action], f'the {buttons[action]} button')
            if action.startswith('remove') or action == 'prune':
                self.confirm(label)
        elif action in ('ports', 'open-web'):
            # The button is in the container's details: open its row first.
            button = 'View ports' if action == 'ports' else 'Open in browser'
            if not self.press(on_volumes, label, button, '', tries=2):
                self.press(on_volumes, label, name, f'the row of {name}')
                time.sleep(1.5)
                self.press(on_volumes, f'{label}-open', button, f'the {button} button')
        elif action in ('inspect', 'inspect-failed'):
            self.press(on_volumes, label, name, f'the row of {name}')
        else:
            raise StepFailed(f'The driver has no Desktop click for {action}', 'driver')

    def close(self):
        self.app.kill()
        self.screen.close()


def recover():
    """End what a failed course left: its engine, containers and session file."""
    subprocess.run(['wsl.exe', '--terminate', 'podbag'], capture_output=True, timeout=120)
    for file in (POINTER,):
        try:
            file.unlink()
        except FileNotFoundError:
            pass


class Run:
    def __init__(self, track, folder):
        self.track = track
        self.folder = folder
        self.steps = open(folder / 'steps.jsonl', 'a', encoding='utf-8')
        self.desktop = Desktop(folder) if track == 'desktop' else None

    def record(self, **fields):
        self.steps.write(json.dumps(fields) + '\n')
        self.steps.flush()

    def advance(self, terminal, expected, seconds):
        """Wait until the course is at step EXPECTED; the snapshot."""
        end = time.monotonic() + seconds
        while True:
            terminal.pump(0.5)
            snapshot = view()
            if snapshot and snapshot['stage'] == expected:
                return snapshot
            if terminal.ended or not terminal.process.isalive():
                raise StepFailed('The practice session ended before the step was checked')
            if time.monotonic() >= end:
                at = snapshot['stage'] if snapshot else 'no session'
                raise StepFailed(f'The course stayed at {at} for {seconds} s after the input')

    def act(self, terminal, step, snapshot, label):
        """Do the step in this run's interface; what was entered."""
        check = step['check']['kind']
        command = snapshot.get('command')
        ui = snapshot.get('ui')
        action, name = (ui['action'], ui['name']) if ui else (CHECK_ACTIONS.get(check), step['check'].get('name'))
        by_ui = check in CHECK_ACTIONS or (ui and self.track != 'cli')
        if not by_ui:
            if self.track == 'tui':
                terminal.key(':')
                terminal.wait_prompt(30)
            output = terminal.run(command)
            if self.track == 'tui':
                terminal.line('exit')
                terminal.wait_screen('actions', 30)
            return {'command': command}, output
        entered = {'action': action, 'name': name}
        if self.track == 'desktop':
            self.desktop.do(action, name, snapshot, command, label)
            return entered, ''
        if self.track == 'cli':
            # A step with no command is done in the TUI, opened from the training shell.
            terminal.wait_prompt(30)
            terminal.line('podbag tui --no-mouse')
            terminal.wait_screen('actions', 60)
        tui_do(terminal, action, name, snapshot, command)
        return entered, ''

    def after_ui(self, terminal, step):
        """Leave the TUI (CLI track) or its text view, and close the browser a step opened."""
        check = step['check']['kind']
        if self.track == 'desktop':
            if check == 'desktop-browser':
                time.sleep(2)
                self.desktop.front()
            return
        if check == 'desktop-browser':
            time.sleep(2)
            subprocess.run(['taskkill', '/F', '/T', '/IM', 'msedge.exe'], capture_output=True)
        terminal.key('\x1b')
        terminal.key('\x1b')
        if self.track == 'cli':
            terminal.key('q')
            terminal.wait_prompt(30)

    def course(self, lesson, package):
        steps = package['steps']
        keys = [step['key'] for step in steps]
        log = self.folder / f'{lesson}.terminal.log'
        terminal = Terminal(['lab', 'start', lesson, '--lang', 'en', *(['--tui'] if self.track == 'tui' else [])], log)
        passed, failure = 0, None
        try:
            try:
                if self.track == 'tui':
                    terminal.wait_screen('actions', 300)
                else:
                    terminal.wait_prompt(300)
            except StepFailed as error:
                raise StepFailed(f'The practice session did not start: {error}') from error
            for index, step in enumerate(steps):
                label = f'{lesson}-{index + 1:02}-{step["key"]}'
                started = time.monotonic()
                entry = {'lesson': lesson, 'track': self.track, 'index': index + 1, 'key': step['key'],
                         'check': step['check']}
                mark = len(terminal.text)
                try:
                    if step['check']['kind'] == 'finish':
                        entry['input'] = {'command': 'q' if self.track == 'tui' else 'exit'}
                        if self.track == 'tui':
                            terminal.key('\x1b')
                            terminal.key('q')
                        else:
                            terminal.wait_prompt(30)
                            terminal.line('exit')
                        code = terminal.finish()
                        if code != 0 or 'Lab complete' not in terminal.text[mark:]:
                            raise StepFailed(f'The session ended with exit code {code} and without "Lab complete"')
                        if POINTER.exists():
                            raise StepFailed('The session file was left behind')
                    else:
                        snapshot = view()
                        if not snapshot or snapshot['stage'] != step['key']:
                            at = snapshot['stage'] if snapshot else 'no session'
                            raise StepFailed(f'The course is at {at}, not at {step["key"]}')
                        before = state_of(snapshot, step['check'].get('name'))
                        entry['input'], printed = self.act(terminal, step, snapshot, label)
                        if 'command' in entry['input']:
                            # The command checked its step before the prompt came back.
                            try:
                                after = self.advance(terminal, keys[index + 1], 8)
                            except StepFailed as error:
                                last = ' / '.join(line.strip() for line in printed.splitlines()[1:] if line.strip())
                                raise StepFailed(f'{error}. The command printed: {last[-300:]}') from error
                        else:
                            slow = 420 if entry['input']['action'] == 'pull' else 150
                            after = self.advance(terminal, keys[index + 1], slow)
                        entry['state'] = [before, state_of(after, step['check'].get('name'))]
                        if 'action' in entry['input']:
                            self.after_ui(terminal, step)
                            if self.track == 'desktop':
                                time.sleep(1.2)
                                frame = self.desktop.screen.frame(f'{label}-after')
                                entry['pressed'] = self.desktop.pressed.name
                                entry['window'] = frame.file.name
                                entry['window_text'] = frame.text(self.desktop.split)[-600:]
                    entry['status'] = 'pass'
                    passed += 1
                    if self.desktop:
                        self.desktop.screen.keep(*([frame.file, self.desktop.pressed] if 'window' in entry else []))
                except StepFailed as error:
                    output = terminal.text[mark:][-1500:]
                    limited = any(word in terminal.text[mark:] for word in LIMITED)
                    entry.update(status='fail', reason=str(error), output=output,
                                 source='environment' if limited else error.source,
                                 terminal=terminal.shown()[-2500:])
                    if self.desktop:
                        try:
                            entry['window'] = self.desktop.screen.frame(f'{label}-failed').file.name
                        except StepFailed:
                            pass
                        self.desktop.screen.files = []
                    failure = entry
                entry['seconds'] = round(time.monotonic() - started, 1)
                self.record(**entry)
                print(f'{entry["status"].upper():5} {self.track} {label} {entry["seconds"]} s'
                      + (f' :: {entry["reason"]}' if failure else ''), flush=True)
                if failure:
                    break
        except Exception as error:  # noqa: BLE001 - one course's trouble must not end the run
            source = error.source if isinstance(error, StepFailed) else 'driver'
            failure = {'lesson': lesson, 'track': self.track, 'index': passed + 1, 'key': keys[passed],
                       'status': 'fail', 'reason': f'{type(error).__name__}: {error}', 'source': source,
                       'output': terminal.text[-1500:]}
            self.record(**failure)
            print(f'FAIL  {self.track} {lesson} :: {failure["reason"]}', flush=True)
        finally:
            terminal.close()
            if failure or POINTER.exists():
                recover()
        return {'lesson': lesson, 'steps': len(steps), 'passed': passed,
                'failed': {k: failure.get(k) for k in ('index', 'key', 'reason', 'source')} if failure else None}

    def close(self):
        self.steps.close()
        if self.desktop:
            self.desktop.close()


def install_docker_cli():
    """Put the Docker CLI and its Compose plugin in Podbag's WSL distribution. The courses'
    `docker` steps run there, and the distribution has no program but the engine."""
    copy = ('cp /usr/local/bin/docker /host/bin/docker && mkdir -p /host/libexec/docker/cli-plugins && '
            'cp /usr/local/libexec/docker/cli-plugins/docker-compose /host/libexec/docker/cli-plugins/')
    for image in DOCKER_CLI_IMAGES:
        done = subprocess.run([str(PODBAG), 'run', '--rm', '-v', '/usr/local:/host', image, 'sh', '-c', copy],
                              timeout=900)
        if done.returncode == 0:
            break
    else:
        raise SystemExit('Could not copy the Docker CLI into the Podbag distribution')
    for program in (['/usr/local/bin/docker', '--version'],
                    ['/usr/local/libexec/docker/cli-plugins/docker-compose', 'version']):
        subprocess.run(['wsl.exe', '-d', 'podbag', '--exec', *program], check=True, timeout=120)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--track', choices=['cli', 'tui', 'desktop'])
    parser.add_argument('--evidence', type=Path)
    parser.add_argument('--lessons', default='')
    parser.add_argument('--name', help='the evidence folder of this run, when not the track')
    parser.add_argument('--install-docker-cli', action='store_true')
    args = parser.parse_args()
    if args.install_docker_cli:
        return install_docker_cli()
    if not args.track or not args.evidence:
        parser.error('--track and --evidence are required')
    only = [name for name in args.lessons.replace(' ', '').split(',') if name]
    evidence = args.evidence.resolve()
    found = courses(evidence / 'modules', only)
    folder = evidence / (args.name or args.track)
    folder.mkdir(parents=True, exist_ok=True)
    version = subprocess.run([str(PODBAG), '--version'], capture_output=True, text=True, timeout=600).stdout.strip()
    print(f'{version}: {len(found)} courses in the {args.track} track', flush=True)
    for lesson, file, _ in found:
        subprocess.run([str(PODBAG), 'lab', 'install', str(file)], check=True, timeout=120)
    recover()
    run = Run(args.track, folder)
    results = []
    try:
        for lesson, _, package in found:
            result = run.course(lesson, package)
            # A registry's pull limit is the network's, and a missed button is the driver's:
            # neither says anything about Podbag, so do the course once more.
            if result['failed'] and result['failed']['source'] in ('environment', 'driver'):
                time.sleep(90 if result['failed']['source'] == 'environment' else 5)
                result = dict(run.course(lesson, package), first_attempt=result['failed'])
            results.append(result)
            (folder / 'summary.json').write_text(json.dumps({'track': args.track, 'version': version,
                                                              'courses': results}, indent=1))
    finally:
        run.close()
    total = sum(r['steps'] for r in results)
    passed = sum(r['passed'] for r in results)
    failed = sum(1 for r in results if r['failed'])
    print(f'{args.track}: {passed} of {total} steps passed, {failed} failed checks, {total - passed - failed} unreached')


if __name__ == '__main__':
    sys.exit(main())
