import {chromium} from 'playwright';
import assert from 'node:assert/strict';
import {mkdir,readFile} from 'node:fs/promises';
import http from 'node:http';
import {compactDays} from '../api.js';

const server=http.createServer(async(req,res)=>{
 try {
  const path=new URL(req.url,'http://localhost').pathname;
  const files={'/':'index.html','/app.js':'app.js','/dates.js':'dates.js','/regions.js':'regions.js','/style.css':'style.css','/brand/logo.svg':'brand/logo.svg','/brand/favicon.svg':'brand/favicon.svg'};
  for(const asset of ['sw.js','manifest.webmanifest','brand/app-192.png','brand/app-512.png'])files['/'+asset]=asset;
  if(!files[path]) {res.writeHead(404);res.end();return;}
  const types={js:'text/javascript',css:'text/css',svg:'image/svg+xml',png:'image/png',webmanifest:'application/manifest+json'};
  res.writeHead(200,{'Content-Type':types[path.split('.').at(-1)]??'text/html; charset=utf-8'});
  res.end(await readFile(new URL(`../public/${files[path]}`,import.meta.url)));
 } catch {res.writeHead(500);res.end();}
});
await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
server.unref();
const browser=await chromium.launch({headless:true,...(process.env.CHROMIUM_PATH?{executablePath:process.env.CHROMIUM_PATH}:{})});
try {
 const page=await browser.newPage({viewport:{width:1280,height:1000}});
 const errors=[];page.on('pageerror',error=>errors.push(error.message));
 await page.clock.install({time:new Date('2026-11-13T20:15:00Z')});
 const groups=Object.fromEntries(Array.from({length:12},(_,i)=>[
  `${Math.floor(i/2)+1}.${i%2+1}`,Array.from({length:48},(_,slot)=>slot%12<5?false:true)
 ]));
 let fixture={region:'o',source:'https://www.dtek-oem.com.ua/ua/shutdowns',
  current:{days:['2026-11-13','2026-11-14'].map(date=>({date,groups})),retainedDates:[]},
  previous:{days:['2026-11-13','2026-11-14'].map(date=>({date,groups:Object.fromEntries(Object.keys(groups).map(group=>[group,Array(48).fill(true)]))}))},
  emergency:{active:false,message:null,areas:[],checkedAt:'2026-11-13T20:15:00Z'},
  api:{refreshIntervalSeconds:120,nextRefreshAt:'2026-11-13T20:17:00Z',endpoint:'/api/v1/schedules'},
  telegramEnabled:true,telegramUsername:'dtekschedule_bot',
  checkedAt:'2026-11-13T20:15:00Z',lastSuccess:'2026-11-13T20:15:00Z'};
 const endpoint=/\/api\/v1\/schedules(?:\?.*)?$/;
 const apiFixture=({current,previous,api,...rest})=>({
  ...rest,...api,days:compactDays(current?.days??[]),retainedDates:current?.retainedDates??[],
  previousDays:compactDays(previous?.days??[])
 });
 await page.route(endpoint,route=>route.fulfill({json:apiFixture(fixture),headers:{Age:'12','CF-Cache-Status':'HIT'}}));
 await page.goto(process.env.UI_URL||`http://127.0.0.1:${server.address().port}`);
 await page.waitForSelector('.track',{state:'attached'});
 assert.deepEqual(await page.locator('.day-heading h2').allTextContents(),['Сьогодні · 13 листопада','Завтра · 14 листопада']);
 const switchView=page.getByRole('switch',{name:'Погодинна шкала'});
 assert.equal(await switchView.isChecked(),false);
 assert.equal(await page.locator('#today .interval-pill').first().isVisible(),true);
 assert.equal(await page.locator('#today .track').first().isVisible(),false);
 assert.equal(await page.locator('#tomorrow').isVisible(),false);
 await mkdir('artifacts',{recursive:true});
 for(const width of [1440,1024,768,390,320]){
  await page.setViewportSize({width,height:844});
  assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth));
  await page.locator('#today .interval-pill').first().waitFor({state:'visible'});
 }
 await page.setViewportSize({width:1280,height:1000});
 await page.screenshot({path:'artifacts/intervals-desktop.png'});
 await page.locator('#jump-tomorrow').click();
 assert.equal(await page.locator('#tomorrow').isVisible(),true);
 await switchView.focus();
 await switchView.press('Space');
 assert.equal(await page.locator('#today .track').first().isVisible(),true);
 assert.equal(await page.locator('#tomorrow .track').first().isVisible(),true);
 assert.equal(await page.locator('.track').count(),24);
 assert.equal(await page.locator('#notice').textContent(),'');
 assert.equal(await page.locator('#badge').textContent(),'Актуальний графік');
 assert.equal(await page.locator('.now').count(),12);
 assert.equal(await page.locator('.change-outline').count(),96);
 assert.equal(await page.locator('.change-outline').first().evaluate(el=>getComputedStyle(el).borderTopStyle),'solid');
 assert.equal(await page.locator('.change-outline').first().evaluate(el=>getComputedStyle(el).borderTopColor),'rgb(255, 114, 125)');
 await mkdir('artifacts',{recursive:true});
 await page.screenshot({path:'artifacts/two-days-desktop.png',fullPage:true});
 await page.selectOption('#group','2.1');
 assert.equal(await page.locator('.track').count(),2);
 assert.deepEqual(await page.locator('.group').allTextContents(),['2.1 •','2.1 •']);
 await page.reload();await page.waitForSelector('.track',{state:'attached'});
 assert.equal(await page.locator('#group').inputValue(),'2.1');
 assert.equal(await switchView.isChecked(),true);
 assert.equal(await page.locator('.track').count(),2);
 assert.equal(await page.locator('a[href="https://github.com/Daniell2019UKR/esvitlo"]').count(),1);
 assert.equal(await page.locator('#telegram a').getAttribute('href'),'https://t.me/dtekschedule_bot');
 assert.match(await page.locator('#api-status').textContent(),/21:17|22:17/);
 await page.setViewportSize({width:390,height:844});
 await page.selectOption('#group','favorites');
 const favorites=page.locator('#favorites input');
 await favorites.nth(0).check();
 await favorites.nth(2).check();
 assert.equal(await page.locator('#today .track').count(),2);
 await page.reload();
 await page.waitForFunction(()=>document.querySelectorAll('#today .track').length===2);
 assert.equal(await page.locator('#favorites input:checked').count(),2);
 await page.selectOption('#group','2.1');
 assert.equal(await page.locator('#my-group-state').textContent(),'За графіком світло є');
 assert.equal(await page.locator('#my-group-next').textContent(),'Наступне відключення завтра о 00:00');
 assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
 assert.equal(await page.locator('.scroll').evaluateAll(elements=>elements.every(el=>el.scrollWidth<=el.clientWidth)),true);
 assert.ok(await page.locator('.interval-pill.off').first().isVisible());
 await page.setViewportSize({width:320,height:700});
 assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth));
 await page.setViewportSize({width:390,height:844});
 await page.screenshot({path:'artifacts/two-days-mobile.png',fullPage:true});
 await page.selectOption('#group','');
 const toggle=page.locator('#today .group-details').first();
 const intervals=page.locator('#today .mobile-intervals').first();
 assert.equal(await intervals.isVisible(),true);
 await page.screenshot({path:'artifacts/all-groups-mobile.png'});
 await toggle.click();
 assert.equal(await toggle.getAttribute('aria-expanded'),'false');
 assert.equal(await intervals.isVisible(),false);
 await page.clock.runFor(30000);
 assert.equal(await intervals.isVisible(),false);
 await toggle.click();
 assert.equal(await intervals.isVisible(),true);
 await page.locator('#jump-tomorrow').click();
 assert.equal(await page.locator('#tomorrow').isVisible(),true);
 assert.equal(await page.locator('#today').isVisible(),false);
 assert.equal(await page.locator('#jump-tomorrow').getAttribute('aria-current'),'true');
 await page.selectOption('#group','2.1');

 fixture.emergency={active:true,message:'У Одеському та Подільському районах введені екстрені відключення. <script>alert(1)</script>',areas:['Одеському та Подільському районах'],checkedAt:'2026-11-13T20:15:00Z'};
 await page.reload();await page.waitForSelector('#emergency:not([hidden])');
 assert.match(await page.locator('#emergency-message').textContent(),/Одеському та Подільському/);
 assert.equal(await page.locator('#emergency script').count(),0);
 assert.match(await page.locator('#badge').textContent(),/Екстрені/);
 assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
 fixture.emergency.message='У Одеському та Подільському районах введені екстрені відключення.';
 await page.reload();await page.waitForSelector('#emergency:not([hidden])');
 await page.screenshot({path:'artifacts/emergency-mobile.png',fullPage:true});
 fixture.emergency.stale=true;
 await page.reload();await page.waitForSelector('#emergency:not([hidden])');
 assert.match(await page.locator('#emergency-status').textContent(),/Актуальність зараз не підтверджено/);
 fixture.emergency.stale=false;
 fixture.error='Не вдалося отримати графік';
 fixture.emergency.kind='unplanned';
 await page.reload();await page.waitForSelector('#emergency:not([hidden])');
 assert.match(await page.locator('#emergency-title').textContent(),/Аварійні/);
 assert.match(await page.locator('#emergency-status').textContent(),/Перевірено/);
 fixture.error=null;fixture.emergency={active:false,message:null,areas:[]};

 fixture.current.retainedDates=['2026-11-13'];
 await page.reload();await page.waitForSelector('.cached');
 assert.match(await page.locator('#badge').textContent(),/збережені/);
 fixture.current.days=fixture.current.days.slice(0,1);
 await page.reload();await page.waitForSelector('.empty',{state:'attached'});
 assert.match(await page.locator('.empty').textContent(),/на завтра/);

 fixture.current.days=['2026-11-13','2026-11-14'].map(date=>({date,groups}));
 fixture.current.retainedDates=[];
 await page.reload();await page.waitForSelector('.track',{state:'attached'});
 await page.clock.setFixedTime(new Date('2026-11-13T22:00:00Z'));
 await page.clock.runFor(30000);
 assert.deepEqual(await page.locator('.day-heading h2').allTextContents(),['Сьогодні · 14 листопада','Завтра · 15 листопада']);
 assert.equal(await page.locator('.track').count(),1);
 assert.match(await page.locator('.empty').textContent(),/на завтра/);
 groups['2.1'][34]=false;
 groups['2.1'][35]=true;
 fixture.previous.days[1].groups['2.1'][35]=false;
 await page.reload();await page.waitForSelector('.change-outline.change-restored',{state:'attached'});
 const touching=page.locator('.change-outline.change-added.joins-right');
 assert.equal(await touching.evaluate(el=>getComputedStyle(el).borderTopRightRadius),'0px');
 assert.equal(await touching.evaluate(el=>getComputedStyle(el).borderTopLeftRadius),'2px');
 assert.equal(await page.locator('.change-outline.change-restored').evaluate(el=>getComputedStyle(el).borderTopLeftRadius),'0px');
 await page.setViewportSize({width:800,height:900});
 await page.locator('#today .track').first().waitFor({state:'visible'});
 await page.locator('#today .day-chart').screenshot({path:'artifacts/mobile-outline-corners.png'});
 assert.deepEqual(errors,[]);
 await page.route('**/api/v1/schedules?region=k&include=previous',route=>route.fulfill({status:503,json:apiFixture({...fixture,region:'k',source:'https://www.dtek-kem.com.ua/ua/shutdowns',current:null,previous:null,emergency:{active:false}})}));
 await page.selectOption('#region-select','k');
 await page.waitForSelector('#today .empty');
 assert.equal(await page.locator('#region').textContent(),'Київ');
 assert.equal(await page.locator('#group').inputValue(),'');
 assert.equal(await page.locator('#emergency').isVisible(),false);
 assert.equal(await page.locator('#public-api').getAttribute('href'),'/api/v1/schedules?region=k');
 assert.equal(await page.locator('#group option[value="60.1"]').count(),1);
 await page.selectOption('#region-select','o');
 await page.waitForSelector('.track',{state:'attached'});
 assert.equal(await page.locator('#group').inputValue(),'2.1');
 let limitedRequests=0;
 const limitedRoute=async route=>{
  limitedRequests++;
  if(limitedRequests===1)await route.fulfill({status:429,headers:{'Retry-After':'20'}});
  else await route.fulfill({json:apiFixture(fixture)});
 };
 await page.route(endpoint,limitedRoute);
 await page.evaluate(()=>window.dispatchEvent(new Event('online')));
 await page.getByText('Сервер просить зачекати. Повторимо перевірку автоматично.').waitFor();
 assert.ok(await page.locator('.track').count());
 await page.clock.runFor(10000);
 assert.equal(limitedRequests,1);
 await page.clock.setFixedTime(new Date('2026-11-13T22:00:23Z'));
 await page.clock.runFor(13000);
 await page.waitForFunction(()=>!document.querySelector('#notice').textContent.includes('Сервер просить'));
 assert.equal(limitedRequests,2);
 await page.unroute(endpoint,limitedRoute);
 const unavailableRoute=route=>route.fulfill({status:503,json:{region:'o',source:fixture.source,emergency:fixture.emergency}});
 await page.route(endpoint,unavailableRoute);
 await page.reload();
 await page.getByText('Показуємо збережений графік.').waitFor();
 assert.ok(await page.locator('.track').count());
 assert.equal(await page.locator('#badge').textContent(),'Є збережені дані');
 await page.unroute(endpoint,unavailableRoute);
 if(!process.env.UI_URL){
  await page.waitForFunction(()=>Boolean(navigator.serviceWorker.controller));
  const response=await page.request.get(new URL('/manifest.webmanifest',page.url()).href);
  assert.equal((await response.json()).display,'standalone');
  await page.unroute(endpoint);
  await page.context().setOffline(true);
  await page.reload();
  await page.waitForSelector('.track',{state:'attached'});
  assert.equal(await page.locator('#notice').textContent(),'Показуємо збережений графік.');
  assert.equal(await page.locator('#group').inputValue(),'2.1');
  await page.context().setOffline(false);
 }
 console.log('UI passed: both dates, persistent group filter, GitHub/bot links, mobile layout without horizontal scrolling, emergency and stale warning, cached/unpublished days, Kyiv midnight; no browser errors.');
} finally {await browser.close();server.close();}
