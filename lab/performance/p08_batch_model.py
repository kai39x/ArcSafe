"""Model journal sync grouping for Safe extraction using an immutable synthetic source."""

from itertools import product
import json


FILES = frozenset(range(8))


def prefixes(entries):
    ordered = sorted(entries)
    return [frozenset(ordered[:length]) for length in range(len(ordered) + 1)]


def recover(source, staged_files, final_files, staged_records, published_records):
    if not published_records <= staged_records & final_files:
        raise ValueError('Publication was recorded without durable output')
    if not staged_records <= staged_files | final_files:
        raise ValueError('Staging was recorded without a durable file')
    reuse = staged_records | final_files
    decoded_again = source - reuse
    return reuse | decoded_again, decoded_again


def cases():
    empty = frozenset()
    partial = frozenset(sorted(FILES)[:4])
    publishing_files = prefixes(FILES)
    return [
        ('staging_before_sync', [empty, partial], [empty], [empty], [empty]),
        ('staged_files_durable', [FILES], [empty], [empty], [empty]),
        ('staged_journal_before_sync', [FILES], [empty], prefixes(FILES), [empty]),
        ('staged_journal_durable', [FILES], [empty], [FILES], [empty]),
        ('publish_names_before_sync', None, publishing_files, [FILES], [empty]),
        ('published_names_durable', [empty], [FILES], [FILES], [empty]),
        ('published_journal_before_sync', [empty], [FILES], [FILES], prefixes(FILES)),
        ('published_journal_durable', [empty], [FILES], [FILES], [FILES]),
    ]


def main():
    rows = []
    for point, staged_candidates, final_candidates, staged_log, published_log in cases():
        states = []
        for final in final_candidates:
            # Model each rename as keeping the staged name or the durable final name.
            staged_options = [FILES - final] if staged_candidates is None else staged_candidates
            for staged, staged_records, published_records in product(
                    staged_options, staged_log, published_log):
                completed, decoded = recover(FILES, staged, final, staged_records, published_records)
                if completed != FILES:
                    raise ValueError(f'Incomplete recovery at {point}')
                states.append(len(decoded))
        rows.append(dict(point=point, states=len(states), decoded_again_min=min(states),
                         decoded_again_max=max(states), source_releases=0))

    for invalid in ((FILES, frozenset(), FILES, FILES), (frozenset(), frozenset(), FILES, frozenset())):
        try:
            recover(FILES, *invalid)
        except ValueError:
            continue
        raise ValueError('Impossible durable state was accepted')

    # Count only syncs represented here, leaving per-file payload and name barriers in place.
    files = len(FILES)
    print(json.dumps(dict(files=files, modeled_syncs=dict(payload=files, staged_names=files,
                     published_names=files, journal_individual=files * 2, journal_grouped=2,
                     total_individual=files * 5, total_grouped=files * 3 + 2),
                     rejected_impossible_states=2, interruptions=rows), indent=2))


if __name__ == '__main__':
    main()
