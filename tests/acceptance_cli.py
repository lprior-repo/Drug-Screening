"""Run the screener CLI end to end with entirely synthetic evidence and answers.

From the repository root, build the binary and run:
    python3 tests/acceptance_cli.py target/debug/screener
Python 3.11+ and Linux unshare are required. All writes go to a temporary directory.
"""

import argparse
import csv
from decimal import Decimal
import json
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import tomllib


ROOT = Path(__file__).resolve().parents[1]
CYCLE_NOTE = 'Synthetic acceptance scenario and invented cycle assessment.'
OWNER_NOTE = 'Synthetic owner assessment for CLI acceptance only.'
AS_OF = '2026-12-03'
CAPTURED_AT = f'{AS_OF}T00:00:00Z'
CANDIDATE = 'FULL'
CIK = '0000000002'
ANNUAL = 'Our company produces imaginary widgets for diversified customers and recurring-demand markets.'
PROXY = 'The Compensation Committee granted named executive officers performance-based RSUs with payouts determined by three-year relative total shareholder return targets.'
HUMAN_CAPITAL = (
    'Our workforce plan supports employee retention through annual engagement reviews and manager follow-up. '
    'Role-specific training prepares teams to serve customers and maintain product quality. '
    'We monitor vacancies, internal mobility, and completion of required training, then adjust hiring and development programs.'
)
DEEP = ('deep12', 'deep3', 'deep4', 'deep5', 'deep6', 'deep7')


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2) + '\n', encoding='utf-8')


def read_json(path):
    return json.loads(path.read_text(encoding='utf-8'))


def first_hash(output):
    match = re.search(r'\b[0-9a-f]{64}\b', output)
    assert match, output
    return match.group()


def fixture(directory, variant='cheap'):
    root = directory / variant
    shutil.copytree(ROOT / 'fixtures' / 'synthetic', root)
    company = root / 'fmp' / CANDIDATE
    prices = read_json(company / 'prices.json')
    price = {'growth_only': 15.25, 'split': 4.5}.get(variant, 9)
    prices[0].update({field: price for field in ('open', 'high', 'low', 'adjClose', 'close')})
    write_json(company / 'prices.json', prices)
    if variant == 'split':
        write_json(company / 'splits.json', [{'symbol': CANDIDATE, 'date': '2026-06-01', 'numerator': 2, 'denominator': 1}])
    income = read_json(company / 'income.json')[0]
    balances = read_json(company / 'balance.json')
    balance = balances[0]
    if variant == 'missing_bridge':
        write_json(company / 'balance.json', [{**balance, 'cashAndCashEquivalents': None}, *balances[1:]])
    sec = root / 'sec' / CIK
    annual_sections = ('Item 1. Business', 'Item 1A. Risk Factors', 'Item 7. Management Discussion and Analysis', 'Item 8. Financial Statements and Supplementary Data')
    proxy_sections = ('Executive Compensation', 'Corporate Governance', 'Management and Board', 'Human Capital Matters')
    annual_html = '\n'.join(
        f'<h2>{heading}</h2><p>{"Our suppliers may fail to deliver components, which could disrupt production, reduce product sales, and lower revenue from customers." if "Risk Factors" in heading else ANNUAL}</p>'
        for heading in annual_sections
    )
    proxy_html = '\n'.join(
        f'<h2>{heading}</h2><p>{HUMAN_CAPITAL if "Human Capital" in heading else PROXY}</p>'
        for heading in proxy_sections
    )
    for filename, html in [('annual.html', annual_html), ('proxy.html', proxy_html)]:
        (sec / filename).write_text(f'<!doctype html><html><body>{html}</body></html>\n', encoding='utf-8')
    index_path = sec / 'submissions.json'
    index = read_json(index_path)
    recent = index['filings']['recent']
    proxy_index = recent['form'].index('DEF 14A')
    competing_proxy = {column: values[proxy_index] for column, values in recent.items()}
    competing_proxy.update(accessionNumber='0000000002-26-000004', primaryDocument='same-day-proxy.htm')
    for column, value in competing_proxy.items():
        recent[column].append(value)
    write_json(index_path, index)
    if variant == 'non_reliance':
        index_path = sec / 'submissions.json'
        index = read_json(index_path)
        columns = {'accessionNumber': '0000000002-26-000003', 'filingDate': '2026-06-15', 'reportDate': '2026-06-15',
                   'form': '8-K', 'primaryDocument': 'nonreliance.htm', 'items': '4.02'}
        for column, value in columns.items():
            index['filings']['recent'][column].append(value)
        write_json(index_path, index)
    facts = {}
    def fact(concept, value, unit='USD', duration=False):
        row = {'end': income['date'], 'val': value, 'accn': '0000000002-26-000001', 'filed': income['filingDate'],
               'fy': 2025, 'fp': 'FY', 'form': '10-K'}
        if duration:
            row['start'] = '2025-01-01'
        facts[concept] = {'label': concept, 'description': 'Invented synthetic data.', 'units': {unit: [row]}}
    fact('RevenueFromContractWithCustomerExcludingAssessedTax', 160000000 if variant == 'mismatch' else income['revenue'], duration=True)
    fact('OperatingIncomeLoss', income['operatingIncome'], duration=True)
    fact('NetIncomeLoss', income['netIncome'], duration=True)
    fact('WeightedAverageNumberOfDilutedSharesOutstanding', income['weightedAverageShsOutDil'], 'shares', duration=True)
    fact('LongTermDebtCurrent', 0)
    fact('LongTermDebtNoncurrent', balance['totalDebt'])
    fact('ShortTermBorrowings', 0)
    fact('LongTermDebtAndFinanceLeaseObligationsCurrent', 0)
    fact('LongTermDebtAndFinanceLeaseObligationsNoncurrent', balance['totalDebt'])
    fact('CashAndCashEquivalentsAtCarryingValue', balance['cashAndCashEquivalents'])
    fact('ShortTermInvestments', balance['shortTermInvestments'])
    write_json(sec / 'companyfacts.json', {'cik': int(CIK), 'entityName': 'Synthetic Complete Industrial', 'facts': {'us-gaap': facts}})
    manifest_path = root / 'manifest.json'
    manifest = read_json(manifest_path)
    manifest['payloads'] = [row for row in manifest['payloads'] if not (row['dataset'] == 'sec_company_facts' and row['subject'] == f'cik:{CIK}')]
    manifest['payloads'].append({'source': 'sec', 'dataset': 'sec_company_facts', 'subject': f'cik:{CIK}',
                                 'path': f'sec/{CIK}/companyfacts.json', 'retrieved_at': CAPTURED_AT, 'status': 200})
    write_json(manifest_path, manifest)
    return root


class Screener:
    def __init__(self, binary, directory):
        self.binary = binary
        self.dir = directory
        self.store = directory / 'store'
        self.questions = {q['id']: q for q in tomllib.loads((ROOT / 'questions.toml').read_text(encoding='utf-8'))['questions']}
        self.share_basis = self.dir / 'share-basis.json'
        write_json(self.share_basis, {'schema_version': 1, 'securities': [{
            'ticker': CANDIDATE, 'price_basis_date': '2026-12-02',
            'diluted_shares_basis_date': 'latest_fiscal_period_end', 'class_claim_multiplier': '1',
            'reason': 'Synthetic closing price and annual count use the fixture conventions.',
        }]})
        self.cycle_answers = self.dir / 'cycle-answers.json'
        write_json(self.cycle_answers, {q['id']: CYCLE_NOTE for q in self.questions.values() if q.get('run_level') and q.get('answer_required', True)})
        framework = (ROOT / 'docs' / 'FRAMEWORK.txt').read_text(encoding='utf-8').splitlines()
        assert {q['framework_line']: q['text'] for q in self.questions.values()} == {
            line: text.strip() for line, text in enumerate(framework, 1) if text.strip()
        }, 'Framework registry does not exactly cover the supplied source'

    def cli(self, *args, network=False):
        prefix = [] if network else ['unshare', '-Urn']
        command = [*prefix, str(self.binary), '--store', str(self.store), *map(str, args)]
        result = subprocess.run(command, cwd=ROOT, capture_output=True, text=True, timeout=30)
        assert result.returncode == 0, f'{args}\n{result.stdout}\n{result.stderr}'
        return result.stdout

    def refresh(self, variant='cheap'):
        source = fixture(self.dir, variant)
        return first_hash(self.cli('refresh', '--fixture', source, '--share-basis', self.share_basis,
                                   '--as-of', AS_OF, '--captured-at', CAPTURED_AT, network=True))

    def rejected_supplement_is_archived(self):
        source = fixture(self.dir, 'rejected-supplement')
        invalid = self.dir / 'invalid-reported-facts.json'
        write_json(invalid, {'issuer_id': f'cik:{CIK}', 'facts': []})
        command = ['unshare', '-Urn', str(self.binary), '--store', str(self.store), 'refresh',
                   '--fixture', str(source), '--reported-facts', str(invalid), '--as-of', AS_OF,
                   '--captured-at', CAPTURED_AT]
        result = subprocess.run(command, cwd=ROOT, capture_output=True, text=True, timeout=30)
        assert result.returncode != 0, result.stdout
        assert 'failed-refresh evidence archived as' in result.stderr, result.stderr
        failures = list((self.store / 'failures').glob('*.json'))
        assert len(failures) == 1, failures
        receipt = read_json(failures[0])
        assert receipt['kind'] == 'blocked_refresh', receipt
        assert any(attempt['source'] == 'local:reported-facts' and attempt['state'] == 'failed'
                   for attempt in receipt['attempts']), receipt
        assert any(gap['code'] == 'reported_facts_rejected' for gap in receipt['gaps']), receipt

    def run(self, snapshot, note=CYCLE_NOTE):
        args = [] if note is None else ['--cycle-note', note, '--cycle-answers', self.cycle_answers]
        output = self.cli('run', '--snapshot', snapshot, *args)
        assert len(output.splitlines()) <= 60, output
        return first_hash(output)

    def replay(self, run, name):
        output = self.dir / f'{name}.json'
        self.cli('replay', '--run', run, '--output', output)
        return output.read_bytes()

    def company(self, run, name):
        result = json.loads(self.replay(run, name))
        assert len(result['companies']) == 4, result['coverage']
        return next(row for row in result['companies'] if row['ticker'] == CANDIDATE)

    def owner_inputs(self, snapshot):
        for question in self.questions.values():
            if question['source'] == 'owner' and question['stage'] != 'run' and question.get('answer_required', True):
                self.cli('owner', '--snapshot', snapshot, '--ticker', CANDIDATE, '--question', question['id'], '--answer', OWNER_NOTE)

    def pack(self, run, part, label, audit=False):
        output = self.dir / f'pack-{label}-{part}.json'
        opts = ['--audit'] if audit else []
        text = self.cli('pack', '--run', run, '--ticker', CANDIDATE, '--part', part, '--output', output, *opts)
        assert ANNUAL not in text and PROXY not in text, text
        payload = read_json(output)
        return payload.get('pack', payload)

    def submit(self, run, pack, label, failure=None, fabricate=False):
        answers, verdicts = [], {}
        for q in pack['questions']:
            qid = q['id']
            registry = self.questions[qid]
            filt = registry['filter']
            verdicts[filt] = 'pass'
            quote, location = citation(pack, q)
            answers.append({'question_id': qid, 'answer': 'Entirely synthetic response for CLI acceptance.',
                            'assessment': 'favorable' if quote else 'unknown', 'quote': quote,
                            'location': location, 'confidence': 'low' if q['source'] == 'web' else 'high'})
        basis = {}
        if failure is not None:
            q = next(q for q in pack['questions'] if self.questions[q['id']]['filter'] == failure
                     and self.questions[q['id']].get('basis_for_fail') and q['source'] == 'annual_report')
            answer = next(a for a in answers if a['question_id'] == q['id'])
            assert answer['quote'], q
            answer['assessment'] = 'unfavorable'
            if fabricate:
                answer['quote'] = 'This invented quote is deliberately absent from the pack.'
            verdicts[failure] = 'fail'
            basis[failure] = [q['id']]
        flag_answers = {}
        for flag in pack['raised_flags']:
            sentence = f'{flag}. Synthetic evidence only.'
            named = next(a for a in answers
                         if self.questions[a['question_id']]['source'] != 'owner'
                         and len(f"{a['answer']} {sentence}".split()) <= 60)
            named['answer'] += f' {sentence}'
            flag_answers[flag] = named['question_id']
        path = self.dir / f'answer-{label}.json'
        write_json(path, {'schema_version': 1, 'pack_hash': pack['hash'], 'registry_version': pack['registry_version'],
                          'prompt_version': 'synthetic-cli-acceptance-1', 'model_name': 'synthetic-test-no-model',
                          'answered_at': CAPTURED_AT, 'answers': answers, 'certainty_tier': 'a' if pack['stage'] == 'light' else None,
                          'filters': [{'filter': f, 'verdict': v, 'fail_basis': basis.get(f, [])} for f, v in verdicts.items()],
                          'owner_notes': {}, 'run_note': None,
                          'flag_answers': flag_answers})
        return self.cli('ingest', '--run', run, '--input', path)


def citation(pack, question):
    source = question['source']
    facts = pack['computed_facts']
    if source in {'owner', 'computed'}:
        key = f"owner:{question['id']}" if source == 'owner' else next((k for k, v in facts.items() if v.strip()), None)
        if key in facts:
            return facts[key], f'computed:{key}'
    if source in {'annual_report', 'proxy'}:
        preferred = ANNUAL if source == 'annual_report' else PROXY
        for index, section in enumerate(pack['sections']):
            if section.get('source') == source and preferred in section['text']:
                offset = section['text'].index(preferred)
                line = section['start_line'] + section['text'][:offset].count('\n')
                return preferred, f'section:{index}:{line}'
    return '', ''


def test_workflow(screener):
    initial = screener.refresh()
    qualification = screener.dir / 'qualification.json'
    screener.cli('qualify', '--snapshot', initial, '--output', qualification)
    receipt = read_json(qualification)
    assert receipt['mode'] == 'fixture' and receipt['universe_members'] == 4, receipt
    assert 0 < receipt['extraction_passed'] <= receipt['extraction_attempts'], receipt
    assert receipt['extraction_passed'] + receipt['extraction_failed'] == receipt['extraction_attempts'], receipt
    assert not receipt['live_filing_qualification_passed'], receipt
    print('Offline qualification reports synthetic extraction and leaves live qualification open')
    screener.owner_inputs(initial)
    pending = screener.run(initial)
    first = screener.company(pending, 'initial')
    initial_coverage = json.loads(screener.cli('coverage', '--run', pending))
    assert initial_coverage['universe'] == 4 and initial_coverage['light_card'] == 0
    assert CANDIDATE in screener.cli('queue', '--run', pending)
    assert first['status'] == 'needs_research', first
    value = Decimal(first['metrics']['no_growth']['value_per_share']['value'])
    assert abs(value - Decimal('23.01376263111645420490997702')) < Decimal('1e-20'), first
    growth = Decimal(first['metrics']['growth']['value_per_share']['value'])
    assert abs(growth - Decimal('24.95198125015130247733521776')) < Decimal('1e-20'), first
    assert screener.run(initial) == pending
    assert screener.replay(pending, 'initial-repeat') == (screener.dir / 'initial.json').read_bytes()
    print('Initial run: independent decimal valuation oracles, deterministic network-isolated replay')

    missing = screener.company(screener.run(screener.refresh('missing_bridge')), 'missing')
    assert missing['status'] == 'data_incomplete', missing
    assert 'cashandcashequivalents' in missing['metrics']['no_growth']['value_per_share']['value'].lower(), missing
    print('Named missing-data state')

    light = screener.pack(pending, 'light', 'initial')
    proxy_sources = [source for source in light['source_refs'] if source['kind'] == 'proxy']
    assert [source['reference'] for source in proxy_sources] == [
        '0000000002-26-000002/synthetic-proxy.htm'
    ], proxy_sources
    screener.submit(pending, light, 'light')
    deep_run = screener.run(initial)
    deep = screener.company(deep_run, 'after-light')
    assert deep['status'] == 'deep_review', deep
    packs = {part: screener.pack(deep_run, part, 'regular') for part in DEEP}
    screener.submit(deep_run, packs['deep12'], 'fabricated', failure=1, fabricate=True)
    assert screener.company(screener.run(initial), 'after-fabricated')['status'] != 'rejected'
    for part, pack in packs.items():
        screener.submit(deep_run, pack, part)
    ready_run = screener.run(initial)
    ready = screener.company(ready_run, 'ready')
    assert ready['status'] == 'ready_for_decision', (ready['status'], ready['reasons'], ready['evidence']['filters'])
    ready_coverage = json.loads(screener.cli('coverage', '--run', ready_run))
    assert ready_coverage['light_card'] == 1 and ready_coverage['complete_deep'] == 1, ready_coverage
    no_note = screener.company(screener.run(initial, note=None), 'no-note')
    assert no_note['status'] != 'ready_for_decision', no_note
    note_only_run = first_hash(screener.cli('run', '--snapshot', initial, '--cycle-note', CYCLE_NOTE))
    note_only = screener.company(note_only_run, 'note-only')
    assert note_only['status'] == 'deep_review', note_only
    assert len(screener.cli('explain', '--run', ready_run, '--ticker', CANDIDATE).splitlines()) <= 80
    screener.cli('decision', '--run', ready_run, '--ticker', CANDIDATE, '--action', 'accept', '--reason', OWNER_NOTE)
    full = screener.dir / 'owner-decision.json'
    screener.cli('explain', '--run', ready_run, '--ticker', CANDIDATE, '--full', full)
    assert read_json(full)['owner_decision']['reason'] == OWNER_NOTE
    assert screener.replay(ready_run, 'ready-repeat') == (screener.dir / 'ready.json').read_bytes()
    csv_path = screener.dir / 'ready.csv'
    screener.cli('export', '--run', ready_run, '--format', 'csv', '--output', csv_path)
    with csv_path.open(newline='', encoding='utf-8') as stream:
        exported = list(csv.DictReader(stream))
    assert len(exported) == 4 and any(row['ticker'] == CANDIDATE and row['status'] == 'ready_for_decision' for row in exported)
    print('Stored light and deep answers: fabricated quote downgraded, owner note gated Ready, replay identical')

    mismatch = screener.company(screener.run(screener.refresh('mismatch')), 'mismatch')
    assert mismatch['status'] == 'data_incomplete', mismatch
    assert any('revenue' in reason.lower() and 'mismatch' in reason.lower() for reason in mismatch['reasons']), mismatch
    stale_run = screener.run(screener.refresh('non_reliance'))
    stale = screener.company(stale_run, 'stale')
    assert stale['status'] == 'needs_research', stale
    changes = screener.cli('diff', '--from', ready_run, '--to', stale_run)
    assert 'new filing' in changes, changes
    print('SEC mismatch blocks the price-qualified issuer and non-reliance expires answers')

    screener.submit(deep_run, packs['deep12'], 'wrong-rejection', failure=1)
    rejected_run = screener.run(initial)
    rejected = screener.company(rejected_run, 'rejected')
    assert rejected['status'] == 'rejected', rejected
    audit = screener.cli('audit', '--run', rejected_run)
    assert CANDIDATE in audit, audit
    near = screener.cli('near-miss', '--run', rejected_run)
    assert CANDIDATE in near and 'exactly one' in near, near
    for part in DEEP:
        blind = screener.pack(rejected_run, part, 'audit', audit=True)
        assert blind['hash'] != packs[part]['hash'], blind['hash']
        screener.submit(rejected_run, blind, f'audit-{part}')
    audited_run = screener.run(initial)
    audited = screener.cli('audit', '--run', audited_run)
    rows = [json.loads(line) for line in audited.splitlines() if line.startswith('{')]
    assert any(row['ticker'] == CANDIDATE and row['disagreement'] for row in rows), audited
    assert screener.replay(ready_run, 'ready-after-ingest') == (screener.dir / 'ready.json').read_bytes()
    print('Blind audit surfaced a disagreement and prior run replay survived answer version changes')

    split = screener.company(screener.run(screener.refresh('split')), 'split')
    split_value = Decimal(split['metrics']['no_growth']['value_per_share']['value'])
    assert abs(value - 2 * split_value) < Decimal('1e-20'), split
    print('Post-fiscal 2-for-1 split preserves price-to-value ratio')



def test_growth_gate(screener):
    snapshot = screener.refresh('growth_only')
    screener.owner_inputs(snapshot)
    initial = screener.run(snapshot)
    screener.submit(initial, screener.pack(initial, 'light', 'growth'), 'growth-light')
    light = screener.run(snapshot)
    for part in DEEP:
        if part != 'deep6':
            screener.submit(light, screener.pack(light, part, 'growth'), f'growth-{part}')
    blocked = screener.company(screener.run(snapshot), 'growth-blocked')
    assert blocked['status'] == 'deep_review', blocked
    assert any('filter 6' in reason.lower() for reason in blocked['reasons']), blocked
    screener.submit(light, screener.pack(light, 'deep6', 'growth'), 'growth-deep6')
    ready = screener.company(screener.run(snapshot), 'growth-ready')
    assert ready['status'] == 'ready_for_decision' and ready['chosen_lens'] == 'growth', ready
    print('Only the growth lens clears its trigger, requiring Filter 6')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='screener-acceptance-') as work:
        binary, directory = args.binary.resolve(), Path(work)
        screener = Screener(binary, directory)
        screener.rejected_supplement_is_archived()
        test_workflow(screener)
        growth = directory / 'growth-scenario'
        growth.mkdir()
        test_growth_gate(Screener(binary, growth))


if __name__ == '__main__':
    main()
