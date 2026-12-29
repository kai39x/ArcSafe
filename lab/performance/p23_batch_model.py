"""P23: read-only model. No extraction, filesystem mutations or release authority."""

import argparse
from dataclasses import dataclass, replace
from hashlib import sha256
from io import BytesIO
import json
from pathlib import Path
import random
import zipfile


EVIDENCE = Path(__file__).resolve().parents[2] / 'docs/arcsafe-progress/evidence'
WIDTHS = (1, 2, 4, 8)
UNIT = 4096
MIB = 1024**2
COUNT = 512


def require(condition, message):
    if not condition:
        raise ValueError(message)


def fixture():
    """Rebuild P02 small-files in memory and read the actual ZIP offsets."""
    rng = random.Random(2202)
    stream = BytesIO()
    with zipfile.ZipFile(stream, 'w') as archive:
        for i in range(COUNT):
            info = zipfile.ZipInfo(f'group-{i // 64}/data-{i:03}.bin')
            archive.writestr(info, rng.randbytes(4096))
    source = stream.getvalue()
    with zipfile.ZipFile(BytesIO(source)) as archive:
        entries = archive.infolist()[::-1]
        payloads = tuple(archive.read(entry) for entry in entries)
    return source, entries, payloads


def profile(phase, case):
    path = EVIDENCE / phase / 'candidate.jsonl'
    rows = [json.loads(line) for line in path.read_text(encoding='utf-8').splitlines()]
    row, = [r for r in rows if r.get('case') == case and r.get('verified') == COUNT]
    require(row['returncode'] == 0, 'failed reference run')
    stages = row['profile']['stages']
    syncs = {key: dict(calls=value['calls'], ns=value['exclusive_ns'])
             for key, value in stages.items() if key.endswith('_sync')}
    return dict(build=rows[0]['builds'][row['build']]['sha256'], syncs=syncs,
                verified=row['verified'], evidence=f'{phase}/candidate.jsonl',
                archive=next(r['archive'] for r in rows if r.get('case') == case and 'archive' in r))


def barriers(source):
    observed = {key: profile('P21', key) for key in ('target', 'reserve')}
    observed['safe_flat'] = profile('P22', 'flat')
    for key in ('target', 'reserve'):
        trace = observed[key]
        require(trace['archive'] == dict(bytes=len(source), sha256=sha256(source).hexdigest()),
                'P21 fixture mismatch')
        require(trace['syncs']['journal_sync']['calls'] == COUNT * 3 + 3, 'Max-Space count')
    require(observed['safe_flat']['syncs']['journal_sync']['calls'] == COUNT * 2 + 2,
            'Safe count')
    # P is a publication receipt, never permission to release a group.
    # Only the two journal barriers for staging/publication are hypothetical.
    # Each Cut, payload, directory and source barrier remains individual.
    fixed = {k: v['calls'] for k, v in observed['target']['syncs'].items()
             if k != 'journal_sync'}
    counts = []
    for width in WIDTHS:
        grouped = 2 * (COUNT // width)
        saved = 2 * COUNT - grouped
        counts.append(dict(width=width, staged_and_published=grouped, saved=saved,
                           individual_cut=COUNT, max_journal=grouped + COUNT + 3,
                           safe_journal=grouped + 2, max_other=fixed,
                           max_total=sum(fixed.values()) + grouped + COUNT + 3))
    return dict(observed=observed, hypothetical=counts)


def rounded(size):
    return (size + UNIT - 1) // UNIT * UNIT


def space_trace(entries, original, width, reserve, single_tail=False):
    """Mirror plan.rs for this ZIP. Credits are arithmetic only, one per member."""
    journal = rounded(4096 + 1400 * len(entries) +
                      7 * sum(len(e.filename.encode()) for e in entries))
    floor = 8 * MIB + reserve
    parents = set()
    staged = final = credit = peak = 0

    def point(event, index):
        nonlocal peak
        intact = floor + journal + staged + final
        need = intact - credit
        peak = max(peak, need)
        return dict(event=event, index=index, floor=floor, journal=journal, staged=staged,
                    published=final, prior_credit=credit, need=need, running_peak=peak,
                    need_without_credit=intact)

    yield point('journal', None)
    start = 0
    while start < len(entries):
        size = 1 if single_tail and start >= len(entries) - width else width
        group = range(start, min(start + size, len(entries)))
        charges = {}
        for i in group:
            entry = entries[i]
            parent = entry.filename.split('/')[0]  # One directory level in P02.
            charges[i] = rounded(entry.file_size) + UNIT * (5 + (parent not in parents))
            parents.add(parent)
            staged += charges[i]
            yield point('stage_and_verify', i)
        yield point('staged_sync', start)
        for i in group:
            staged -= charges[i]
            final += charges[i]
            yield point('publish_and_sync_names', i)
        yield point('published_sync', start)
        # Optimistic lower bound. No credit before every name and log barrier.
        # Separate verification, authorization and Cut cost for each hypothetical step.
        for i in group:
            yield point('individual_recheck', i)
            credit = rounded(original) - rounded(entries[i].header_offset)
            yield point('individual_plan_credit', i)
        start += len(group)


def space(entries, original, detail):
    results = []
    for reserve in (0, 256 * MIB):
        reference = list(space_trace(entries, original, 1, reserve))
        ceiling = reference[-1]['running_peak']
        require(ceiling == 19648512 + reserve and reference[0]['journal'] == 794624,
                'P22 plan mismatch')
        for width in WIDTHS:
            steps = list(space_trace(entries, original, width, reserve))
            peak = max(steps, key=lambda s: s['need'])
            excess = peak['need'] - ceiling
            require(steps[-1]['staged'] == 0 and steps[-1]['published'] == 12615680,
                    'incorrect final allocation')
            require(steps[-1]['running_peak'] == peak['need'], 'peak mismatch')
            # At exactly the old peak, losing one byte immediately before that
            # write must stop even the one-file path. Never reduce the reserve.
            first_over = next((s['index'] for s in steps if s['need'] > ceiling), None)
            require((first_over is None) == (width == 1), 'unexpected admission')
            require(excess == (width - 1) * UNIT, 'unexpected peak delta')
            tail = list(space_trace(entries, original, width, reserve, single_tail=True))
            tail_peak = max(s['need'] for s in tail)
            require(tail_peak == ceiling, 'single tail mismatch')
            result = dict(width=width, reserve=reserve, steps=len(steps), ceiling=ceiling,
                          peak=peak, extra=excess, first_over_index=first_over,
                          max_staged=max(s['staged'] for s in steps),
                          intact_peak=max(s['need_without_credit'] for s in steps),
                          single_tail_peak=tail_peak,
                          single_tail_saved_syncs=2 * (COUNT - COUNT // width - width + 1),
                          fits_at_ceiling=excess <= 0, fits_after_loss=peak['need'] <= ceiling - 1)
            if detail:
                result['trace'] = steps
                result['single_tail_trace'] = tail
            results.append(result)
    return results


@dataclass(frozen=True)
class State:
    # Tuples contain bytes or None for each member. The log is an abstract
    # sequence of complete (phase, index) frames plus an optional incomplete tail.
    staged: tuple
    final: tuple
    log: tuple = ()
    torn: bool = False


def frames(n):
    return tuple((phase, i) for phase in ('S', 'P') for i in range(n))


def log_steps(state, target, label):
    """Any complete prefix since the preceding barrier can survive a write."""
    base = len(state.log)
    for end in range(base, len(target)):
        yield label + '_before_write', replace(state, log=target[:end])
        for kept in range(base, end + 1):
            yield label + '_mid_write', replace(state, log=target[:kept], torn=True)
            yield label + '_after_write', replace(state, log=target[:kept])
        yield label + '_after_write', replace(state, log=target[:end + 1])
    for kept in range(base, len(target) + 1):
        yield label + '_before_sync', replace(state, log=target[:kept])
        if kept < len(target):
            yield label + '_before_sync', replace(state, log=target[:kept], torn=True)
    yield label + '_after_sync', replace(state, log=target)


def put(values, i, value):
    return values[:i] + (value,) + values[i + 1:]


def resume(state, source, expected):
    """Yield possible re-interruptions. The last state is the completed replay."""
    n = len(expected)
    order = frames(n)
    seen = len(state.log)
    require(source == expected, 'source mismatch')
    require(state.log == order[:seen], 'corrupt or out-of-order frame')
    require(not state.torn or seen < len(order), 'unexpected tail')
    # This schedule appends no P frame until all names have been synced.
    if seen > n:
        require(all(v is not None for v in state.final), 'missing published group member')
    for i, data in enumerate(expected):
        stage, final = state.staged[i], state.final[i]
        require(stage is None or final is None, 'two names')
        if final is not None:
            require(seen >= n and final == data, 'untracked or modified output')
        if stage is not None and i < seen:
            require(stage == data, 'modified logged stage')
    if state.torn:
        # Project only the valid prefix in memory, never edit a real journal.
        state = replace(state, torn=False)
        yield 'prefix_revalidated', state
    # A visible prefix or name alone does not prove a completed barrier.
    if seen:
        yield 'replay_prefix_synced', state
    for i, data in enumerate(source):
        if state.final[i] is not None:
            yield 'replay_final_verified_and_synced', state
            continue
        if state.staged[i] == data:
            yield 'replay_stage_verified_and_synced', state
            continue
        yield 'before_stage', state
        if i >= seen:
            yield 'partial_unlogged_stage', replace(state, staged=put(state.staged, i, data[:1]))
        else:
            # A missing logged stage is rebuilt privately from the intact source.
            yield 'private_rebuild_incomplete', state
        state = replace(state, staged=put(state.staged, i, data))
        yield 'stage_verified_synced', state
    if seen < n:
        yield from log_steps(state, order[:n], 'staged')
        state = replace(state, log=order[:n])
    for i in range(n):
        if state.final[i] is not None:
            continue
        require(state.staged[i] == expected[i], 'prepublish check')
        yield 'before_publish', state
        # Pre-directory barrier: old name, absent name (retry from source),
        # or new name. Prior directory barriers remain in force.
        unnamed = replace(state, staged=put(state.staged, i, None))
        yield 'rename_old', state
        yield 'rename_missing', unnamed
        state = replace(unnamed, final=put(state.final, i, state.staged[i]))
        yield 'rename_new', state
        yield 'directories_synced', state
    if seen < 2 * n:
        yield from log_steps(state, order, 'published')
        state = replace(state, log=order)
    yield 'verified_complete', state


def describe(point, s, source_bytes):
    def present(values):
        return [i for i, data in enumerate(values) if data is not None]

    return dict(point=point, source_bytes=source_bytes, stages=present(s.staged),
                finals=present(s.final), valid_frames=len(s.log), torn=s.torn,
                recorded_publications=max(0, len(s.log) - len(s.final)),
                restage=[i for i, (a, b) in enumerate(zip(s.staged, s.final))
                         if b is None and (a is None or len(a) != UNIT)])


def recovery(payloads, width, source_bytes, detail):
    src = payloads[:width]
    empty = (None,) * width
    start = State(empty, empty)
    done = State(empty, src, frames(width))

    def replay(s):
        return list(resume(s, src, src))

    scenarios = list(dict.fromkeys(replay(start)))
    totals = {}
    repeated = 0
    for point, state in scenarios:
        steps = replay(state)
        require(steps[-1][1] == done, point)
        for _, during in steps:
            require(replay(during)[-1][1] == done, 'second interruption')
            repeated += 1
        totals[point] = totals.get(point, 0) + 1
    require(all(s == done for _, s in replay(done)), 'non-idempotent recovery')

    modified = put(src, 0, bytes([src[0][0] ^ 1]) + src[0][1:])
    invalid = {
        'changed_source': (start, modified),
        'changed_output': (replace(done, final=modified), src),
        'missing_output': (replace(done, final=put(src, 0, None)), src),
        'changed_logged_stage': (State(modified, empty, frames(width)[:width]), src),
        'unexpected_final': (State(empty, src), src),
        'two_names': (replace(done, staged=src), src),
        'bad_complete_frame': (replace(done, log=done.log[:-1] + (('bad', 0),)), src),
        'publish_before_stage': (State(empty, src, (('P', 0),)), src),
    }
    if width > 1:
        invalid['missing_peer_after_first_publication_frame'] = (
            State(empty, put(src, width - 1, None), frames(width)[:width + 1]), src)
    refusals = {}
    for name, (state, data) in invalid.items():
        try:
            next(resume(state, data, src))
        except ValueError as exc:
            refusals[name] = str(exc)
        else:
            raise ValueError(f'accepted {name}')
    result = dict(width=width, cases=len(scenarios), interrupted_again=repeated,
                  torn=sum(s.torn for _, s in scenarios), by_point=totals,
                  refused=refusals, idempotent=True, source_bytes=source_bytes)
    if detail:
        result['states'] = [describe(p, s, source_bytes) for p, s in scenarios]
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--detail', action='store_true', help='include each step and recovery case')
    args = parser.parse_args()
    source, entries, payloads = fixture()
    original = sha256(source).hexdigest()
    result = dict(barriers=barriers(source), space=space(entries, len(source), args.detail),
                  recovery=[recovery(payloads, w, len(source), args.detail) for w in WIDTHS],
                  source_sha256=original, actual_releases=0)
    require(sha256(source).hexdigest() == original, 'source changed')
    print(json.dumps(result, indent=None if args.detail else 2))


if __name__ == '__main__':
    main()
