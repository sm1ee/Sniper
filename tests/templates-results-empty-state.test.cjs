const test = require('node:test');
const assert = require('node:assert/strict');
const { fixture, scan, inside, settle } = require('./templates-lifecycle-fixture.cjs');

async function openJob(f, job) {
  f.jobs.set('session-a', [job]);
  await f.controller.syncSession();
  f.get('ScanJobs').dispatch('click', { target: inside(f.get('ScanJobs').children[0]) });
  await settle();
}

test('Matched only describes the recent log when an older retained match has rolled out', async () => {
  const f = await fixture();
  const job = scan('retained-match', 'session-a', 'completed');
  job.sent = 201; job.planned = 201; job.matched = 1;
  job.recent = Array.from({ length: 200 }, (_, index) => ({
    at: String(index), template_id: 'example-template', method: 'GET',
    url: `https://app.example.com/recent/${index}`, status: 404, ms: 1, matched: false,
  }));
  job.results = [{ record_id: 'retained-record', template_id: 'example-template', method: 'GET', url: 'https://app.example.com/earlier' }];
  await openJob(f, job);
  assert.equal(f.get('ResultsRows').children.length, 200);
  f.get('ResultsMatched').dispatch('click');
  assert.match(f.get('ScanJobs').children[0].children[1].textContent, /201 of 201 sent · 1 matched/);
  assert.equal(f.get('ResultsRows').children[0].children[0].textContent, 'No matches in the recent request log.');
  assert.equal(job.results[0].record_id, 'retained-record', 'the retained match is not discarded');
  f.get('ResultsMatched').dispatch('click');
  assert.equal(f.get('ResultsRows').children.length, 200);
  f.controller.dispose();
});

test('a scan has no pane before a request is chosen, and says beside the table what went wrong', async () => {
  const f = await fixture();
  const job = { ...scan('quiet-job', 'session-a', 'completed'), auto: false, library: 'v10.5.2', rate: 10, concurrency: 4, max_requests: 10000, allow_risks: ['intrusive'], history: 'all',
    recent: [{ at: '0', template_id: 'example-template', method: 'GET', url: 'https://quiet-job.example.com/', error: 'timeout', ms: 1 }] };
  await openJob(f, job);
  assert.equal(f.get('Detail').hidden, true);
  assert.equal(f.get('ResultsTitle').textContent, 'https://quiet-job.example.com', 'the counts are on the card');
  assert.deepEqual(f.get('ResultsNote').children, []);
  const facts = f.get('ScanJobs').children[0].title;
  for (const fact of ['Manual scan', 'v10.5.2', '10 a second', 'limit 10,000', 'Allowed risks: intrusive', 'every request']) assert.ok(facts.includes(fact), fact);
  assert.equal(f.get('ResultsTitle').title, facts);

  f.get('ResultsRows').dispatch('click', { target: inside(f.get('ResultsRows').children[0]) });
  assert.equal(f.get('Detail').hidden, false);
  f.get('Detail').dispatch('click', { target: inside({ dataset: { detailClose: '' } }) });
  assert.equal(f.get('Detail').hidden, true);

  Object.assign(job, { warnings: ['1 template was not sent.'], skipped_targets: ['https://down.example.com'], redirects_not_followed: 2 });
  f.runTimers(); await f.controller.syncSession(); await settle();
  assert.deepEqual(f.get('ResultsNote').children.map((line) => line.textContent),
    ['1 template was not sent.', 'Not sent to https://down.example.com', '2 redirects not followed']);
  f.controller.dispose();
});

for (const [status, message] of [['running', 'No requests yet'], ['completed', 'No requests']]) {
  test(`an unfiltered ${status} empty job keeps its concise empty state`, async () => {
    const f = await fixture(); await openJob(f, scan('empty-job', 'session-a', status));
    assert.equal(f.get('ResultsRows').children[0].children[0].textContent, message);
    f.controller.dispose();
  });
}
