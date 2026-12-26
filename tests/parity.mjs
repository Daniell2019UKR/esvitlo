import assert from 'node:assert/strict';
import {mkdir,writeFile} from 'node:fs/promises';
import {resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

const [reference, base='http://127.0.0.1:3100', mode] = process.argv.slice(2);
const now = Date.parse('2026-12-04T12:00:00.000Z');
const dates = ['2026-12-04','2026-12-05'];
const slots = Array(48).fill(true);
slots.splice(4,3,false,false,null);
const other = Array(48).fill(true);
const state = {
  region:'o',source:'https://www.dtek-oem.com.ua/ua/shutdowns',
  dataSource:'https://www.dtek-oem.com.ua/ua/shutdowns',
  current:{region:'o',receivedAt:'2026-12-04T11:55:01.000Z',retainedDates:[dates[1]],
    days:[{date:dates[0],groups:{'1.1':slots,'1.2':slots,'2.1':other}},{date:dates[1],groups:{'1.1':other}}]},
  previous:{days:[{date:dates[0],groups:{'1.1':other,'1.2':slots,'2.2':slots}},{date:dates[1],groups:{'1.1':slots}}]},
  checkedAt:'2026-12-04T11:59:20.000Z',lastSuccess:'2026-12-04T11:59:20.000Z',error:null,
  emergency:{active:false,message:null,areas:[],checkedAt:'2026-12-04T11:59:20.000Z',stale:false},
  api:{endpoint:'/api/v1/schedules',refreshIntervalSeconds:180,nextRefreshAt:'2026-12-04T12:01:15.000Z'},
  telegramEnabled:false,telegramUsername:null
};

if (mode === 'seed') {
  await mkdir('fixtures',{recursive:true});
  await writeFile('fixtures/state-o.json',JSON.stringify(state));
  process.exit(0);
}

const {schedulesResponse} = await import(pathToFileURL(resolve(reference,'api.js')));
const queries = [
 '', '?format=slots', '?group=1.2&include=previous', '?group=1.2&format=slots&include=previous',
 '?date=2026-12-04', '?date=2026-12-05&include=previous', '?date=2026-12-06',
 '?group=100.9','?date=2026-02-30','?include=all','?format=json','?extra=1','?group=1.1&group=1.2',
];
for (const query of queries) {
  const target = new URL('/api/v1/schedules'+query,base);
  const expected = schedulesResponse(target,state,{now});
  const actual = await fetch(target);
  assert.equal(actual.status,expected.status,query);
  assert.deepEqual(await actual.json(),JSON.parse(expected.body),query);
  for (const header of ['cache-control','etag','retry-after']) {
    const value = Object.entries(expected.headers).find(([name])=>name.toLowerCase()===header)?.[1]??null;
    assert.equal(actual.headers.get(header),value,query+' '+header);
  }
}
const endpoint = base+'/api/v1/schedules';
const etag = (await fetch(endpoint)).headers.get('etag');
assert.equal((await fetch(endpoint,{headers:{'If-None-Match':'W/'+etag}})).status,304);
assert.equal(await (await fetch(endpoint,{method:'HEAD'})).text(),'');
assert.equal((await fetch(endpoint,{method:'OPTIONS'})).status,204);
const missing = await fetch(endpoint+'?region=d');
assert.equal(missing.status,200);
assert.deepEqual((await missing.json()).days,[]);
assert.equal((await fetch(endpoint+'?region=constructor')).status,400);
assert.equal((await fetch(base+'/api/v1/address-watch',{method:'POST'})).status,410);
assert.equal((await (await fetch(base+'/api/v1/regions')).json()).regions.length,24);
assert.match(await (await fetch(base+'/')).text(),/queue-picker/);
console.log('v2.6.0 parity: 13 query cases, cache headers, HEAD, CORS, missing snapshots, region catalog and homepage');
