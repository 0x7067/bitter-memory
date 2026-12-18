"""Synthetic workflow cards. Columns: subsystem, symptom, retired fix, fix, check, next action, absent term."""
CARDS = """spool|missing tail|truncate|atomic rename|replay|interrupt a flush|redis
consolidator|range mismatch|echo|derive bounds|window test|review model output|entropy
cache|expired entries|mtime|absolute deadline|offline startup|rotate scope|oauth
search|quoted punctuation|discard|token fallback|Unicode query|inspect ranking|billing
backfill|wrong chronology|wall clock|source timestamps|import twice|compare counts|ntp
migration|schema drift|reset|transaction|old snapshot|test rollback|postgres
hooks|slow append|synchronous upload|local queue|latency sample|trace startup|email
projection|wrong project|basename|canonical path|worktree test|audit aliases|purchase
transport|retry storm|busy loop|jitter|outage drill|limit retries|kafka
dedupe|repeated turns|content hash|stable identity|repeat prompt|inspect collisions|oracle
summary|stale facts|overwrite|compare evidence|late delivery|inspect conflicts|invoice
episodes|missing turns|offset|sequence cursor|sparse range|verify coverage|branding
sqlite|locked writes|spin|busy timeout|parallel ingest|inspect checkpoint|mongodb
pagination|broken emoji|byte offsets|character indexing|round trip|test boundaries|paypal
metadata|empty title|replace|partial update|late upsert|check tags|smtp
release|binary mismatch|shared target|private build|version check|stage rollout|luxury
cluster|config drift|manual patch|reconcile|dry run|compare manifests|cosmos
browser|missing session|fresh profile|reuse login|cookie test|confirm account|telemetry
ssh|denied mount|remote cd|source copy|clean build|inspect permissions|stripe
mirror|download unavailable|retry forever|alternate host|checksum|verify encoding|twilio
desktop|window mismatch|coordinates|element reference|focus check|resize view|cloudflare
worker|stuck job|long sleep|bounded polling|timeout test|record exit|mariadb
sandbox|cache pollution|global home|temporary directory|clean environment|pin tools|dockerhub
registry|dependency drift|latest|frozen lock|offline install|compare hashes|pinterest
review|lost attribution|squash default|preserve trailers|history check|verify author|twitch""".splitlines()


def cases():
    for i, card in enumerate(CARDS):
        topic, symptom, old, fix, check, todo, absent = card.split('|')
        sessions = {
            f'{i}-old': [f'{topic} failed with {symptom}. Tried {old}.'],
            f'{i}-new': [f'{topic} replaced {old} with {fix}. Verified by {check}.',
                         f'{topic} next step is to {todo}.'],
        }
        # Natural questions and agent-selected keyword searches are separate.
        old_id, new_id = sessions
        before, after, action = (old_id, 1), (new_id, 1), (new_id, 2)
        queries = [
            (f'What caused trouble with {topic}?', symptom, [before]),
            (f'How was {topic} verified?', f'{topic} verified', [after]),
            (f'What replaced {old} for {topic}?', f'{topic} {old}', [before, after]),
            (f'Where did we leave {topic}?', f'What is the next step for {topic}?', [action]),
            (f'Did {topic} use {absent}?', f'{topic} {absent}', []),
        ]
        yield i, sessions, queries
