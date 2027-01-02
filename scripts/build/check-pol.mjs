import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, readdirSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = fileURLToPath(new URL('../../', import.meta.url));
const pol = resolve(process.argv[2] ?? join(root, '../pol'));
const source = name => import(pathToFileURL(join(pol, 'packages', name)));
const { Cid, RAW, decode, verifyRecord, bodyCid, findBlobRefs, publicKeyOf, toMultikey } = await source('zu/src/index.ts');
const { Takes, Reels, readTranscript, readTranslation } = await source('app-kit/src/kinds/tape.ts');
const { Materials, archiveItems } = await source('app-kit/src/kinds/archive.ts');
const { v02ArchiveOf } = await source('app-kit/src/kinds/v02.ts');
const signer = toMultikey(publicKeyOf(new Uint8Array(32).fill(5)));
const types = new Map([Takes, Reels, Materials].map(kind => [kind.type, kind]));
const formats = new Set();
const states = new Set();
const dir = mkdtempSync(join(tmpdir(), 'zutalk-pol-'));
const read = file => readFileSync(join(dir, file));
let count = 0;
let translations = 0;
try {
  execFileSync('cargo', ['test', '--locked', '-p', 'zutalk-core', '--test', 'core_it', '--',
    'pol_host::live_cost_uses_the_issued_connection', 'city::a_recording_goes_to_an_event', 'city::master_goes', 'city::podcast_goes', 'city::meeting_goes', 'venue::venue_mode_spools', 'venue::boot_with_venue',
  ], { cwd: root, stdio: 'inherit', env: { ...process.env, ZUTALK_ARCHIVE_FIXTURES: dir } });
  const { LedgerBook } = await source('svc-zutalk/src/ledger.ts');
  const live = decode(read('live.drisl'));
  const settle = decode(read('settle.drisl'));
  assert.equal(live.lanes, 3);
  assert.equal(live.count, 3);
  assert.equal(settle.session, 'sess-pol-1');
  assert.equal(settle.usedSeconds, 2);
  const nowMs = Date.UTC(2026, 4, 2);
  for (const rate of [50, 125]) {
    const ledger = new LedgerBook(join(dir, `ledger-${rate}.json`), { microsPerSecond: rate, now: () => nowMs });
    const asker = 'did:zu:ewvi7nxzyoun6zhxrhs64oiz';
    const query = {
      asker, nowMs, isResident: true, residentMonthlyMicros: 75,
      grants: [{ id: 'grant', by: 'city', to: asker, key: 'speech', at: nowMs, micros: 10_000, until: Date.UTC(2026, 5, 2) }],
    };
    const opening = ledger.balance(query);
    assert.equal(opening.left, 10_075);
    const held = ledger.reserveLive({ ...query, ...live, warm: false });
    assert.ok(held.ok);
    assert.equal(held.left, opening.left % (live.lanes * rate));
    assert.equal(ledger.settleSession('other', held.session, 0, nowMs).ok, false);
    assert.equal(ledger.balance(query).left, held.left);
    const close = () => ledger.settleSession(asker, held.session, settle.usedSeconds, nowMs);
    assert.equal(close().alreadyClosed, false);
    assert.equal(close().alreadyClosed, true);
    const after = ledger.balance(query);
    assert.equal(after.left, opening.left - settle.usedSeconds * rate);
    assert.equal(after.residentFree, 0);
    assert.equal(after.grantFree, after.left);
    if (typeof ledger.liveReviews === 'function') {
      const next = new LedgerBook(join(dir, `expiry-${rate}.json`), { microsPerSecond: rate, now: () => nowMs });
      const early = { ...query, grants: [{ ...query.grants[0], until: nowMs + 86_400_000 }] };
      const hold = next.reserveLive({ ...early, ...live, warm: false });
      assert.ok(hold.ok);
      assert.ok(next.settleSession(asker, hold.session, settle.usedSeconds, nowMs).ok);
      const result = next.balance(early);
      assert.equal(result.residentFree, early.residentMonthlyMicros);
      assert.equal(result.grantFree, early.grants[0].micros - settle.usedSeconds * rate);
    }
    console.log('pol quota verified', { rate, opening: opening.left, availableDuringHold: held.left, final: after.left });
  }
  for (const name of readdirSync(dir).filter(file => file.endsWith('.cbor'))) {
    const { recs, blocks } = decode(read(name));
    const items = [];
    for (const header of recs) {
      const verdict = await verifyRecord(header, {
        isKeyOf: (did, key) => did === 'did:zu:ewvi7nxzyoun6zhxrhs64oiz' && key === signer,
      });
      assert.equal(verdict.ok, true, verdict.detail);
      assert.equal(header.to, 'did:zu:citycitycitycitycitycity');
      const body = blocks[header.body];
      assert.equal(bodyCid(body).toString(), header.body.toString());
      assert.ok(types.get(header.type)?.fits(body), header.type);
      for (const blob of findBlobRefs(body)) {
        const bytes = read(blob.ref.toString());
        assert.equal(bytes.length, blob.size);
        assert.equal(Cid.of(RAW, bytes).toString(), blob.ref.toString());
      }
      for (const [n, part] of (body.parts ?? []).entries()) {
        assert.equal(part.n, n);
        assert.equal(part.file, part.blob.ref.toString());
        assert.equal(part.size, part.blob.size);
        assert.equal(part.mime, part.blob.mime);
        assert.equal(part.t0, n ? body.parts[n - 1].t0 + body.parts[n - 1].dur : 0);
        assert.equal(read(part.file).subarray(0, 4).toString(),
          { 'audio/ogg': 'OggS', 'audio/flac': 'fLaC', 'audio/wav': 'RIFF' }[part.mime]);
      }
      if (header.type === Reels.type) {
        states.add(body.state);
        assert.ok(body.parts.length);
        assert.equal(body.mime, 'audio/ogg');
      }
      if (header.type === Takes.type) {
        formats.add(body.mime ?? 'text');
        const transcript = readTranscript(read(body.text.file));
        assert.ok(transcript?.segs.length);
        for (const file of body.translations) {
          const translation = readTranslation(read(file.file));
          assert.equal(translation?.lang, file.lang);
          assert.ok(translation.segs.length);
          assert.ok(translation.segs.every(seg => transcript.segs.some(line => seg.t === line.t)));
          translations++;
        }
      }
      items.push({ ...header, body });
      count++;
    }
    const takes = items.filter(item => item.type === Takes.type);
    if (takes.length) {
      const notes = items.filter(item => item.type === Materials.type);
      assert.equal(notes.length, 1);
      assert.equal(notes[0].key, 'tape-' + takes[0].key);
      assert.equal(notes[0].body.event, takes[0].body.event);
      const archive = archiveItems(v02ArchiveOf([], new Map(), recs[0].to), notes, takes);
      assert.equal(archive[0].body.kind, 'audio');
    }
  }
  assert.deepEqual(formats, new Set(['audio/wav', 'audio/ogg', 'audio/flac', 'text']));
  assert.deepEqual(states, new Set(['sealed', 'recording']));
  assert.ok(translations > 0);
  console.log('pol verified', count, 'signed records and', translations, 'translation files');
} finally {
  rmSync(dir, { recursive: true, force: true });
}
