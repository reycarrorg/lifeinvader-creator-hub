'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const {webcrypto} = require('node:crypto');
const {test} = require('node:test');

const web = process.argv[2] || path.join(__dirname, '../web');
const workspace = fs.readFileSync(path.join(web, 'workspace.js'), 'utf8');
const pro = fs.readFileSync(path.join(web, 'workspace-pro.js'), 'utf8');
const html = fs.readFileSync(path.join(web, 'workspace.html'), 'utf8');

function region(source, start, end) {
 const from = source.indexOf(start), to = source.indexOf(end, from + start.length);
 assert.ok(from >= 0 && to > from, start);
 return source.slice(from, to);
}

function dom() {
 const nodes = new Map();
 function element(id) {
  if (!nodes.has(id)) {
   nodes.set(id, {
    hidden: ['preview-retry', 'roll-import-recovery', 'p5-compare'].includes(id),
    textContent: '', value: '', style: {},
    querySelector(child) { return element(id + child); },
    setAttribute() {}, replaceChildren() {}, classList: {remove() {}, toggle() {}},
    click() { return this.onclick(); }
   });
  }
  return nodes.get(id);
 }
 return element;
}

const original = {
 clip_id: 'local-original', name: 'Synthetic clip', from_sources: true, local_import: true,
 state: 'pending_review', preview_available: true, exported: true, exported_file: 'export.mp4',
 export_url: '/api/workspace/film-roll/local-original/export'
};
const originalUrl = '/api/clips/local-original/video';

function player() {
 const $ = dom();
 // The player markers are derived from the served document, as they are in the browser.
 const generatedPreview = /data-generated-preview="([^"]+)"/.exec(html)?.[1];
 const loads = [], requests = [], notes = [], listeners = new Map(), selections = [];
 const video = {
  src: '', currentTime: 0, duration: Number.NaN, error: null,
  pause() {},
  hasAttribute(key) { return Boolean(this[key]); },
  removeAttribute(key) { this[key] = ''; },
  load() {
   this.error = null;
   this.duration = Number.NaN;
   this.currentTime = 0;
   if (this.src) loads.push(this.src);
  },
  addEventListener(event, callback, options) {
   const entries = listeners.get(event) || [];
   entries.push({callback, once: options?.once});
   listeners.set(event, entries);
  }
 };
 function emit(event) {
  const entries = listeners.get(event) || [];
  listeners.set(event, entries.filter(entry => !entry.once));
  for (const {callback} of entries) callback();
 }
 const noop = () => {};
 const context = vm.createContext({
  $, video, seek: $('seek'), play: $('play'), document: {documentElement: {dataset: {generatedPreview}}},
  selected: null, editState: null, generation: 0, pdState: null, wfSeek: null, activeView: 'studio',
  localStatus: {ffmpeg_ready: true}, exportJobActive: false, lastFailedShipTargets: null,
  labels: {}, drafts: new Map(), durations: new Map(), dimensions: new Map(),
  ed: {stageLabels: {}}, phase5: {step: () => null}, phase5Facts: () => null,
  get(url) { requests.push(url); return Promise.reject(Error('owner_review_local_only')); },
  note(text) { notes.push(text); },
  tone: () => '', requestFromEditor: () => null,
  window: {dispatchEvent(event) { selections.push(event.detail.row.clip_id); }},
  CustomEvent: class { constructor(name, options) { this.detail = options.detail; } },
  updateTime: noop, cancelFrameWatch: noop, updateTrim: noop, refreshDraftEditor: noop,
  renderRoll: noop, renderGallery: noop, approvedSeed: noop, showTranscript: noop,
  workflowFlush: noop, saveDraft: noop, disarmIgPublish: noop, resetEdit: row => {
   context.editState = {duration_ms: 2000, out_ms: 2000, clip_id: row.clip_id};
  },
  loadPlatformDraft: noop, workflowApply: noop, renderPreflight: noop, probeFilmRoll: noop,
  syncReviewButtons: noop, renderQueueProfiles: noop, syncYoutubeDraftButton: noop,
  updateCoverState: noop, workFlow: noop,
  phase5Compare(show) { $('p5-compare').hidden = !show; }
 });
 const regions = [
  ['const phase3Clip=', 'function approvedSeed'],
  ['function renderNvenc()', "if($('edit-mute'))$('edit-mute').onchange"],
  ['function loadNvenc()', 'async function coverBase64'],
  ["$('edit-open-derived').onclick", "if($('edit-open-exports'))"],
  ['function endpoint(', 'function applyProbedTelemetry('],
  ['function select(row)', "if($('sm-speed'))$('sm-speed').onchange"],
  ["video.addEventListener('loadedmetadata',()=>{if(wfSeek", "video.addEventListener('timeupdate',()=>{const row"],
  ["if($('sm-speed'))$('sm-speed').onchange", "video.addEventListener('play',()=>{play.textContent"],
  ['function phase5SourcePair()', 'function phase5Step(']
 ];
 vm.runInContext(regions.map(([from, to]) => region(workspace, from, to)).join('\n'), context);
 return {
  context, $, loads, requests, notes, selections,
  select(row) { context.select({...row}); },
  metadata() { video.duration = 2; emit('loadedmetadata'); },
  fail() { video.error = {code: 4}; emit('error'); },
  video
 };
}

test('owner review displays the generated preview hold without requesting NVENC', async () => {
 const ui = player();
 await ui.context.loadNvenc();
 assert.deepEqual(ui.requests, []);
 assert.equal(ui.$('generated-preview-status').hidden, false);
 assert.match(html, /Generated previews are unavailable in owner review/);
});

test('retry reads the registered original again after the file is restored', () => {
 const ui = player();
 ui.select({...original, preview_available: false});
 assert.equal(ui.$('preview-retry').hidden, false);
 assert.deepEqual(ui.loads, []);
 ui.$('preview-retry').click();
 assert.deepEqual(ui.loads, [originalUrl]);
 ui.fail();
 assert.equal(ui.$('preview-retry').hidden, false);
 ui.$('preview-retry').click();
 ui.metadata();
 assert.deepEqual(ui.loads, [originalUrl, originalUrl]);
 assert.equal(ui.$('preview-retry').hidden, true);
 assert.equal(ui.$('play').disabled, false);
 assert.deepEqual(ui.selections, [original.clip_id]);
});

test('a saved export can open while the original is missing, and an export error returns to the original', () => {
 const ui = player();
 ui.select({...original, preview_available: false});
 assert.equal(ui.$('p5-render').disabled, false);
 ui.context.phase5Swap('render');
 assert.equal(ui.loads.at(-1), original.export_url);
 ui.fail();
 assert.equal(ui.loads.at(-1), originalUrl);
 assert.match(ui.notes.at(-1), /exported MP4 could not play/);
 ui.fail();
 assert.equal(ui.$('preview-retry').hidden, false);
});

test('a late metadata event does not apply an export swap seek to a newly selected clip', () => {
 const ui = player();
 ui.select(original);
 ui.metadata();
 ui.video.currentTime = 1.2;
 ui.context.phase5Swap('render');
 ui.select({...original, clip_id: 'next-original', exported: false, export_url: null});
 ui.metadata();
 assert.equal(ui.video.currentTime, 0);
 assert.deepEqual(ui.selections, [original.clip_id, 'next-original']);
});

function importer(storage, fetch) {
 const $ = dom();
 const context = vm.createContext({
  $, crypto: webcrypto, TextEncoder,
  localStorage: {
   get length() { return storage.size; }, key: index => [...storage.keys()][index],
   getItem: key => storage.get(key), setItem: (key, value) => storage.set(key, value), removeItem: key => storage.delete(key)
  },
  fetch, FormData: class { append() {} },
  app: () => ({note() {}, async reload() {}, refreshLocalStatus() {}, getItems: () => []})
 });
 vm.runInContext(region(pro, '// 8. Drag-and-Drop Local Video Intake', "if ($('roll-drop-input'))"), context);
 return {$, submit: file => context.importLocalVideoFile(file)};
}

test('after an interrupted import, reselecting the file reuses the persisted attempt ID', async () => {
 const storage = new Map(), attempts = [];
 const file = {name: 'sample.mp4', size: 7231, lastModified: 1000};
 const request = async (url, options) => {
  assert.equal(url, '/api/workspace/film-roll/import-file');
  assert.equal(options.method, 'POST');
  attempts.push(options.headers?.['Idempotency-Key']);
  if (attempts.length === 1) throw Error('Response interrupted after upload');
  return {ok: true, async json() { return {clip_id: 'same-original'}; }};
 };
 const initial = importer(storage, request);
 await initial.submit(file);
 assert.equal(initial.$('roll-import-recovery').hidden, false);
 assert.match(attempts[0], /^[0-9a-f-]{36}$/);
 const reopened = importer(storage, request);
 await reopened.submit({...file});
 assert.equal(attempts[1], attempts[0]);
 assert.equal(storage.size, 0);
 await reopened.submit({...file});
 assert.notEqual(attempts[2], attempts[0]);
});

test('the Retry import button resubmits the same attempt and clears the prompt after confirmation', async () => {
 const attempts = [];
 const ui = importer(new Map(), async (url, options) => {
  attempts.push(options.headers?.['Idempotency-Key']);
  if (attempts.length === 1) throw Error('Response interrupted');
  return {ok: true, async json() { return {clip_id: 'same-original'}; }};
 });
 await ui.submit({name: 'sample.mp4', size: 7231, lastModified: 1000});
 assert.equal(ui.$('roll-import-recovery').hidden, false);
 await ui.$('roll-import-retry').click();
 assert.match(attempts[0], /^[0-9a-f-]{36}$/);
 assert.deepEqual(attempts, [attempts[0], attempts[0]]);
 assert.equal(ui.$('roll-import-recovery').hidden, true);
});

test('reopening prompts for the original video and preserves the attempt after a conflict', async () => {
 const storage = new Map(), attempts = [];
 const file = {name: 'sample.mp4', size: 7231, lastModified: 1000};
 const request = async (url, options) => {
  assert.equal(url, '/api/workspace/film-roll/import-file');
  attempts.push(options.headers['Idempotency-Key']);
  if (attempts.length === 1) throw Error('App closed');
  if (attempts.length === 2) return {ok: false, status: 409, async text() {
   return 'This import attempt belongs to a different file.';
  }};
  return {ok: true, async json() { return {clip_id: 'existing-original'}; }};
 };
 await importer(storage, request).submit(file);
 const reopened = importer(storage, request);
 assert.equal(reopened.$('roll-import-recovery').hidden, false);
 assert.equal(reopened.$('roll-import-retry').textContent, 'Choose video to resume');
 const choose = reopened.$('roll-import-resume-file').onchange;
 await choose({currentTarget: {files: [{...file, name: 'different.mp4'}]}});
 assert.equal(attempts.length, 1);
 await choose({currentTarget: {files: [file]}});
 assert.equal(storage.size, 1);
 assert.equal(reopened.$('roll-import-recovery').hidden, false);
 await choose({currentTarget: {files: [file]}});
 assert.deepEqual(attempts, [attempts[0], attempts[0], attempts[0]]);
 assert.equal(storage.size, 0);
 assert.equal(reopened.$('roll-import-recovery').hidden, true);
});
