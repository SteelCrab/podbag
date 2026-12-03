"""Join the three tracks of dev/qa/windows_training.py into one record.

    python dev/qa/windows_training_report.py EVIDENCE [KNOWN.json]

EVIDENCE has cli/, tui/ and desktop/, each with summary.json. The record is a Markdown
table with one row for each course, written to EVIDENCE/coverage.md, and the same numbers
in EVIDENCE/coverage.json. KNOWN.json names the cause of each expected failure, keyed by
`track/course/step`. A failure that is not in it makes the exit code 1.
"""

import json
import sys
from pathlib import Path

TRACKS = [('cli', 'CLI'), ('tui', 'TUI'), ('desktop', 'GUI')]


def main():
    folder = Path(sys.argv[1])
    known = json.loads(Path(sys.argv[2]).read_text()) if len(sys.argv) > 2 else {}
    runs = {}
    for track, _ in TRACKS:
        file = folder / track / 'summary.json'
        if file.is_file():
            runs[track] = json.loads(file.read_text())
    if not runs:
        raise SystemExit(f'No track results in {folder}')
    lessons = {}
    for track, run in runs.items():
        for course in run['courses']:
            lessons.setdefault(course['lesson'], {'steps': course['steps']})[track] = course
    labels = [label for track, label in TRACKS if track in runs]
    lines = [
        '| Lesson | Steps | ' + ' | '.join(labels) + ' | Cause of each failure |',
        '| --- | ---: | ' + ' | '.join('---' for _ in labels) + ' | --- |',
    ]
    totals = {track: {'advertised': 0, 'passed': 0, 'failed': 0} for track in runs}
    unrecorded, causes, seen = [], {}, set()
    for lesson in sorted(lessons):
        row = lessons[lesson]
        cells, why = [], []
        for track, label in TRACKS:
            if track not in runs:
                continue
            course = row.get(track)
            if not course:
                cells.append('not run')
                continue
            total = totals[track]
            total['advertised'] += course['steps']
            total['passed'] += course['passed']
            failed = course['failed']
            if not failed:
                cells.append(str(course['passed']))
                continue
            total['failed'] += 1
            cells.append(f'{course["passed"]} · step {failed["index"]} `{failed["key"]}`')
            key = f'{track}/{lesson}/{failed["key"]}'
            seen.add(key)
            cause = known.get(key)
            if cause:
                source = cause['source']
                text = f'{label}: {source}, {cause["note"]}'
                if cause.get('issue'):
                    text += f' (#{cause["issue"]})'
            else:
                source = failed.get('source') or 'unclassified'
                text = f'{label}: {source}, {failed.get("reason")}'
                unrecorded.append(f'{key}: {failed.get("reason")}')
            causes[source] = causes.get(source, 0) + 1
            why.append(text)
        lines.append(f'| {lesson} | {row["steps"]} | ' + ' | '.join(cells) + ' | ' + '<br>'.join(why) + ' |')
    summary = [
        '| Interface | Advertised steps | Exercised | Passed | Failed checks | Unreached |',
        '| --- | ---: | ---: | ---: | ---: | ---: |',
    ]
    for track, label in TRACKS:
        if track in runs:
            total = totals[track]
            exercised = total['passed'] + total['failed']
            summary.append(f'| {label} | {total["advertised"]} | {exercised} | {total["passed"]} | '
                           f'{total["failed"]} | {total["advertised"] - exercised} |')
    version = next(iter(runs.values()))['version']
    split = ', '.join(f'{count} {source}' for source, count in sorted(causes.items())) or 'none'
    notes = [f'Failed checks by cause: {split}.']
    # The same Docker step before the Docker CLI was copied into the WSL distribution.
    stock = folder / 'stock' / 'summary.json'
    if stock.is_file():
        for course in json.loads(stock.read_text())['courses']:
            failed = course['failed']
            if failed:
                notes.append(f'Without a Docker CLI in the Podbag distribution, {course["lesson"]} stops at step '
                             f'{failed["index"]} `{failed["key"]}`: {failed["reason"]}')
    build = folder / 'build.json'
    source = f' from {json.loads(build.read_text())["url"]}' if build.is_file() else ''
    text = '\n'.join([f'Build under test: `{version}`{source}.', '', *summary, '', *notes, '', *lines, ''])
    (folder / 'coverage.md').write_text(text, encoding='utf-8')
    (folder / 'coverage.json').write_text(json.dumps(
        {'version': version, 'totals': totals, 'causes': causes, 'lessons': lessons}, indent=1))
    print(text)
    for key in sorted(set(known) - seen):
        if key.split('/')[0] in runs:
            print(f'::notice::{key} is recorded as a known failure, and it passed or was not reached')
    for failure in unrecorded:
        print(f'::error::Unrecorded Training failure {failure}')
    return 1 if unrecorded else 0


if __name__ == '__main__':
    sys.exit(main())
