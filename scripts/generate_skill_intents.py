#!/usr/bin/env python3
"""
Generate src/agent/skill_intents.json — comprehensive 700+ skill intent index.
Must be run when adding new skills per AGENTS.md.

Scans repository skills deterministically and generates triggers:
- name, /name, spaced, /spaced
- bigrams/trigrams from name
- aliases for known shorthands
- description bigram

Usage:
  python scripts/generate_skill_intents.py
  # or from repo root: python -m scripts.generate_skill_intents
"""
import argparse, pathlib, json, re
from skill_meta import skill_meta, skill_md_resources

skills_root = pathlib.Path.home() / ".nur" / "skills"
agents_skills_root = pathlib.Path.home() / ".agents" / "skills"
repo_root = pathlib.Path(__file__).parent.parent
output = repo_root / "src" / "agent" / "skill_intents.json"
EXTRA_ALIASES = json.loads((repo_root / "scripts/skill-trigger-aliases.json").read_text(encoding="utf-8"))

STOP = set(["a","an","the","and","or","to","of","for","in","on","at","by","with","from","this","that","these","those","is","are","was","were","be","been","being","have","has","had","do","does","did","will","would","can","could","should","may","might","must","use","using","used","when","where","what","which","who","how","why","into","over","under","about","after","before","your","you","their","them","its","it","as","if","then","than","also","just","only","not","no","yes","any","all","each","other","more","most","some","such","via","per","between","through","during","without","within","skill","skills","agent","agents","help","please","like","make","need","needs","want","wants","get","set","run","work","works","working"])

def gen_triggers(name, desc):
    triggers = set()
    triggers.add(name)
    triggers.add(f"/{name}")
    spaced = name.replace("-", " ")
    triggers.add(spaced)
    triggers.add(f"/{spaced}")
    parts = [p for p in name.split("-") if len(p) >= 2]
    for i in range(len(parts)):
        for j in range(i+1, min(i+3, len(parts))):
            phrase = " ".join(parts[i:j+1])
            if len(phrase) >= 7:
                triggers.add(phrase)
                triggers.add(phrase.replace(" ", "-"))
                triggers.add(f"/{phrase}")
                triggers.add(f"/{phrase.replace(' ', '-')}")
    if "-" not in name and len(name) >= 3:
        triggers.add(name)
        triggers.add(f"/{name}")
    ALIASES = {
        "test-driven-development": ["tdd", "tdd this", "test driven"],
        "systematic-debugging": ["debug systematically"],
        "fable-method": ["think like fable", "fable method", "the fable method"],
        "fable-loop": ["fable loop", "run the fable loop"],
        "fable-judge": ["fable judge", "fable judge this"],
        "scan": ["codebase scan"],
        "interior": [
            "interior.dev",
            "micro interaction",
            "micro-interactions",
            "half second",
            "half-second",
        ],
        "sc-research": [
            "whitehat crypto",
            "smart contract researcher",
            "web3 security research",
            "defi whitehat",
            "sc research",
            # Audit phrasings: the scored matcher prefers these multi-word
            # triggers over the single-word "audit" trigger of the UI-audit
            # skill (session 5b30168a grabbed the wrong lens).
            "smart contract audit",
            "audit smart contracts",
            "audit my contracts",
            "audit the contracts",
            "audit the protocol",
            "contract audit",
            "solidity audit",
            "defi audit",
            "sca audit",
            "sca skills",
            "my sca skills",
        ],
        "ultrafuzz": [
            "ultra fuzz",
            "smart contract fuzzing",
            "agentic fuzzing",
            "fuzz the contracts",
            "fuzz my contracts",
            "fuzzing campaign",
            "monad ultrafuzz",
        ],
        "contest-and-bounty-reporting": [
            "immunefi report",
            "code4rena finding",
            "cantina finding",
            "sherlock contest",
        ],
        "onchain-read-recon": [
            "cast storage",
            "sourcify recon",
            "onchain recon",
        ],
        "reviewing-oracles-and-pricing": [
            "oracle manipulation",
            "flash loan price",
            "chainlink staleness",
        ],
        "writing-foundry-invariant-handlers": [
            "invariant handler",
            "ghost variables",
            "foundry invariant",
        ],
        "reviewing-erc4626-and-vaults": [
            "erc4626",
            "vault inflation",
            "first depositor",
            "belt finance bounty",
        ],
        "reviewing-amm-and-cl-pools": [
            "uniswap callback",
            "concentrated liquidity",
            "amm invariant",
            "balancer rounding",
        ],
        "reviewing-lending-and-liquidations": [
            "liquidation bonus",
            "lending market",
            "bad debt",
            "notional free collateral",
        ],
        "reviewing-bridges-and-messaging": [
            "bridge replay",
            "layerzero",
            "cross chain message",
            "scroll message spoof",
        ],
        "reviewing-upgradeable-proxies": [
            "uninitialized proxy",
            "wormhole uninitialized",
            "uups initialize",
        ],
        "reviewing-l2-sequencer-and-finality": [
            "l2 sequencer",
            "optimism selfdestruct",
            "zksync proof",
        ],
        "reviewing-access-control-and-auth": [
            "missing onlyowner",
            "enzyme privilege",
        ],
        "reviewing-governance-and-timelocks": [
            "governor timelock",
            "flashloan vote",
        ],
        "reviewing-token-standard-pitfalls": [
            "fee on transfer",
            "weird erc20",
        ],
        "reviewing-signatures-permit-and-eip712": [
            "eip-712",
            "permit replay",
            "ecrecover",
        ],
        "reviewing-reentrancy-and-callbacks": [
            "read-only reentrancy",
            "erc777 hook",
        ],
        "formal-verification-halmos-certora-kontrol": [
            "halmos",
            "certora cvl",
            "kontrol",
        ],
        "researcher-gym-and-curriculum": [
            "ethernaut",
            "damn vulnerable defi",
            "cyfrin updraft",
        ],
        "reconstructing-public-postmortems": [
            "defihacklabs",
            "rekt writeup",
        ],
        "battlechain-safe-harbor-whitehat": [
            "battlechain",
            "safe harbor",
        ],
        "auditing-blockchain-clients": [
            "client auditor",
            "firedancer",
        ],
        "historical-smart-contract-vulns": [
            "immunefi bounty library",
            "defi hack history",
            "historical vulns",
            "wormhole bounty class",
            "zachxbt",
            "tayvano",
            "investigator ops",
        ],
        "hunting-x-linked-bounties": [
            "x bounty intel",
            "immunefi payout",
            "paid immunefi",
            "whitehat bounty writeup",
            "satya0x",
            "pwning.eth",
        ],
        "reviewing-solana-programs": [
            "solana program review",
            "anchor audit",
            "missing signer",
            "raydium tick",
        ],
        "reviewing-move-modules": [
            "sui move review",
            "aptos module",
            "shared object acl",
            "sui network shutdown",
        ],
        "reviewing-cosmos-and-ibc": [
            "ibc ics-20",
            "cosmwasm reentrancy",
            "dragonberry",
            "sei bounty",
        ],
        "reviewing-cairo-and-starknet": [
            "cairo rounding",
            "starknet vesu",
            "vesu rounding",
        ],
        "reviewing-bitcoin-adjacent": [
            "bitcoin script review",
            "lightning htlc",
            "stacks clarity",
            "stacks dos bounty",
        ],
        "reviewing-frontend-and-ops-surfaces": [
            "bybit safe ui",
            "permit2 phishing",
            "wallet drainer",
        ],
    }
    alias_kept = []
    ALIASES.update(EXTRA_ALIASES)
    if name in ALIASES:
        for a in ALIASES[name]:
            triggers.add(a)
            alias_kept.append(a)
    tokens = [w.lower() for w in re.findall(r"[A-Za-z0-9]+", desc.lower()) if len(w)>=4 and w not in STOP]
    if len(tokens) >= 2:
        bigram = f"{tokens[0]} {tokens[1]}"
        if len(bigram) >= 10:
            triggers.add(bigram)
    filtered = []
    for t in triggers:
        if len(t) < 5:
            continue
        if " " not in t and "-" not in t and "/" not in t:
            if t != name and len(t) < 7:
                continue
        if t.lower() in STOP:
            continue
        if t.lower().strip("/ ") == "fable":
            continue
        if t.lower() in ["/fable", "fable"]:
            continue
        filtered.append(t)
    filtered = sorted(set(filtered), key=lambda x: (-len(x), x))[:12]
    for a in alias_kept:
        if a not in filtered:
            filtered.append(a)
    # Name-derived triggers (/name, whole name) are the most precise route
    # and must never be capped out by longer alias phrases - losing them
    # broke /sc-research and "use sc-research" matching (2026-09-11).
    for c in (name, f"/{name}", spaced, f"/{spaced}"):
        if len(c) >= 5 and c not in filtered:
            filtered.insert(0, c)
    return filtered

def lock_entries():
    """Vendored skills are not in Git; the upstream lock carries their name
    and description, so the index is the same with or without the files."""
    lock = repo_root / "skills" / "upstream-lock.json"
    if not lock.exists():
        return {}
    return json.loads(lock.read_text(encoding="utf-8")).get("skills", {})


def tracked_skill_files():
  """Tracked SKILL.md paths (resolved, casefolded), or None outside a git checkout."""
  import subprocess
  try:
    out = subprocess.run(
      ["git", "-C", str(repo_root), "ls-files", "-z", "--", "skills"],
      capture_output=True, check=True,
    ).stdout.decode("utf-8", errors="replace")
  except (OSError, subprocess.CalledProcessError):
    return None
  return {
    (repo_root / rel).resolve().as_posix().casefold()
    for rel in out.split(chr(0))
    if rel.endswith("SKILL.md")
  }

def generate(roots, locked=None):
  locked = lock_entries() if locked is None else locked
  candidates = []
  from_lock = set()
  for key, entry in locked.items():
    for resource in skill_md_resources(entry):
      meta = entry.get("meta", {}).get(resource)
      if meta is None:
        raise SystemExit(f"skills/{key}/{resource}: no name/description in upstream-lock.json; run scripts/sync_upstream_skills.py --record-meta")
      md = repo_root / "skills" / key / resource
      from_lock.add(md.as_posix().casefold())
      candidates.append((0, md, meta["name"], meta["description"]))
  # Inside the repository only tracked files count: the vendored mirror is
  # gitignored, so a leftover copy on disk (a tree the lock no longer pins,
  # a nested duplicate) would win a duplicate name locally but not in CI's
  # fresh checkout, and `--check` would pass here and fail there.
  tracked = tracked_skill_files()
  for group, src in enumerate(roots):
    if not src.exists():
        continue
    for md in src.rglob("SKILL.md"):
        if "references" in md.parts or md.as_posix().casefold() in from_lock:
            continue
        if tracked is not None and md.is_relative_to(repo_root) and md.resolve().as_posix().casefold() not in tracked:
            continue
        try:
            text = md.read_text(encoding="utf-8", errors="ignore")
        except:
            continue
        name, desc = skill_meta(text, md.parent.name)
        candidates.append((group, md, name, desc))
  # Roots in order (the repository first, its vendored skills included); within
  # one, path ordering differs between Windows and Unix, so keep duplicate-name
  # precedence identical on every platform, including mixed-case folders.
  candidates.sort(key=lambda c: (c[0], tuple(part.casefold() for part in c[1].parts), c[1].as_posix()))
  skills = []
  for _, md, name, desc in candidates:
        folder = md.parent.name
        if any(s["name"] == name for s in skills):
            continue
        triggers = gen_triggers(name, desc)
        if folder != name:
            for alias in (folder, f"/{folder}", folder.replace("-", " "), f"/{folder.replace('-', ' ')}"):
                if alias not in triggers:
                    triggers.append(alias)
        tokens = [w.lower() for w in re.findall(r"[A-Za-z0-9]+", (name + " " + desc).lower()) if len(w)>=4 and w not in STOP]
        keywords = list(dict.fromkeys(tokens))[:10]
        skills.append({
            "name": name,
            "description": desc[:300],
            "path": md.relative_to(repo_root).as_posix() if md.is_relative_to(repo_root) else str(md),
            "triggers": triggers,
            "keywords": keywords,
            "aliases": [folder] if folder != name else [],
        })

  skills_sorted = sorted(skills, key=lambda x: x["name"])
  return {
    "total_skills": len(skills_sorted),
    "note": "Comprehensive skill intent index - 700+ skills, expanded NL triggers. Must be updated when adding skills per AGENTS.md. Run: python scripts/generate_skill_intents.py",
    "skills": skills_sorted
  }

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--include-installed", action="store_true", help="Include machine-local skills after repository skills")
    parser.add_argument("--check", action="store_true", help="Fail if the committed index differs")
    args = parser.parse_args()
    roots = [repo_root / "skills"]
    if args.include_installed:
        roots += [skills_root, agents_skills_root]
    data = generate(roots)
    rendered = json.dumps(data, indent=2) + "\n"
    if args.check:
        return 0 if output.read_text(encoding="utf-8") == rendered else 1
    output.write_text(rendered, encoding="utf-8")
    print(f"Generated {data['total_skills']} skills -> {output} ({output.stat().st_size} bytes)")
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
