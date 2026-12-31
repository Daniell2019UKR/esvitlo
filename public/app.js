import {regionNames,isRegion,availableGroups,sortGroups} from './regions.js?v=regional';
import {scheduleDates, currentSlot, outageHours, durationText, changedRanges} from './dates.js?v=duration';

const $=s=>document.querySelector(s);
const concept=document.documentElement.classList.contains('concept');
const reducedMotion=matchMedia('(prefers-reduced-motion: reduce)');
function settle(element){
 if(concept&&!reducedMotion.matches&&element){
  element.animate([{opacity:.65,translate:'0 5px'},{opacity:1,translate:'0 0'}],{
   duration:190,easing:'cubic-bezier(.2,.65,.3,1)'
  });
 }
}
let data, region='', filter='', connectionError=false, requestVersion=0;
let retryUntil=0, refreshTimer, rateLimited=false;
const collapsedRows=new Set();
let favorites=[];
const favoriteList=$('#favorites');
const queuePicker=$('#queue-picker');
const queueSummary=queuePicker?.querySelector('summary');
function updateQueueSummary(){
 if(!queuePicker)return;
 const multiple=filter==='favorites';
 const count=favorites.length;
 $('#queue-value').textContent=multiple?(count?`Обрані черги · ${count}`:'Обрані черги'):filter||'Усі групи';
 $('#queue-all').setAttribute('aria-pressed',String(!filter));
 $('#queue-favorites').setAttribute('aria-pressed',String(multiple));
}
function saveGroupSelection(value){
 groupSelect.value=value;
 groupSelect.dispatchEvent(new Event('change',{bubbles:true}));
}
function showFavorites(groups){
 try{favorites=JSON.parse(stored('favorites:'+region)||'null')??[];}catch{favorites=[];}
 if(!Array.isArray(favorites))favorites=[];
 favorites=favorites.filter(group=>groups.includes(group));
 const multiple=!queuePicker||filter==='favorites';
 const layout=JSON.stringify([multiple,groups]);
 if(favoriteList.dataset.layout!==layout)favoriteList.replaceChildren(...groups.map(group=>{
  const label=document.createElement('label');
  const check=document.createElement('input');check.type=multiple?'checkbox':'radio';
  check.name='schedule-queue';check.value=group;
  check.onchange=()=>{
   if(multiple){
    favorites=check.checked?[...new Set([...favorites,group])]:favorites.filter(value=>value!==group);
    remember('favorites:'+region,JSON.stringify(favorites));updateQueueSummary();render();settle($('#chart'));
   }else if(check.checked){
    saveGroupSelection(group);queuePicker.open=false;queueSummary.focus();
   }
  };
  const text=document.createElement('span');text.textContent=group;
  label.append(check,text);return label;
 }));
 favoriteList.dataset.layout=layout;
 for(const check of favoriteList.querySelectorAll('input')){
  check.checked=multiple?favorites.includes(check.value):filter===check.value;
 }
 favoriteList.hidden=!queuePicker&&filter!=='favorites';
 updateQueueSummary();
}
let mobileDay='today';
for(const link of document.querySelectorAll('.day-jump a')){
 link.addEventListener('click',event=>{
  event.preventDefault();
  const day=link.hash.slice(1);
  if(mobileDay===day)return;
  mobileDay=day;
  selectMobileDay();
  settle(document.getElementById(day));
 });
}
function selectMobileDay(){
 $('#chart').dataset.mobileDay=mobileDay;
 for(const link of document.querySelectorAll('.day-jump a')){
  if(link.hash==='#'+mobileDay)link.setAttribute('aria-current','true');
  else link.removeAttribute('aria-current');
 }
}
selectMobileDay();
function stored(key){try{return localStorage.getItem(key)||'';}catch{return '';}}
function remember(key,value){try{localStorage.setItem(key,value);}catch{}}
const themeSwitch=$('#theme-switch');
if(themeSwitch){
 const setDarkTheme=dark=>{
  document.documentElement.classList.toggle('concept-dark',dark);
  themeSwitch.setAttribute('aria-checked',String(dark));
  $('meta[name="theme-color"]').content=dark?'#101725':'#f2f4ed';
 };
 setDarkTheme(stored('esvitlo-theme')!=='light');
 themeSwitch.addEventListener('click',()=>{
  const dark=themeSwitch.getAttribute('aria-checked')!=='true';
  setDarkTheme(dark);
  remember('esvitlo-theme',dark?'dark':'light');
 });
}
const chartView=$('#chart-view');
const viewKey=concept?'concept-schedule-view':'schedule-view';
chartView.checked=(stored(viewKey)||(concept?'chart':'intervals'))==='chart';
const desktopView=matchMedia(concept?'(min-width:951px)':'(min-width:651px)');
function applyScheduleView(){
 document.documentElement.dataset.scheduleView=desktopView.matches&&chartView.checked?'chart':'intervals';
}
desktopView.addEventListener('change',applyScheduleView);
applyScheduleView();
chartView.addEventListener('change',()=>{
 remember(viewKey,chartView.checked?'chart':'intervals');
 applyScheduleView();
 settle($('#chart'));
});
const requested=new URLSearchParams(location.search).get('region');
region=isRegion(requested)?requested:isRegion(stored('region'))?stored('region'):'';
const regionSelect=$('#region-select');
const groupSelect=$('#group');
for(const [code,name] of Object.entries(regionNames))regionSelect.add(new Option(name,code));
if(region)regionSelect.value=region;
function restoreGroup(code, legacy=false,snapshot={region:code}){
 const groups=availableGroups(snapshot);
 if([...groupSelect.options].slice(2).map(option=>option.value).join(',')!==groups.join(',')){
  groupSelect.replaceChildren(new Option('Усі групи',''),new Option('Обрані черги','favorites'),...groups.map(group=>new Option(group,group)));
 }
 filter=stored('group:'+code)||(legacy?stored('group'):'');
 if(legacy&&filter)remember('group:'+code,filter);
 if(filter!=='favorites'&&!groups.includes(filter))filter='';
 showFavorites(groups);
 groupSelect.value=filter;
}
restoreGroup(region);
groupSelect.onchange=e=>{
 filter=e.target.value;
 if(region)remember('group:'+region,filter);
 showFavorites([...groupSelect.options].slice(2).map(option=>option.value));
 render();settle($('#chart'));
};
if(queuePicker){
 $('#queue-native').hidden=true;
 $('.queue-control').hidden=false;
 $('#queue-all').onclick=()=>{saveGroupSelection('');queuePicker.open=false;queueSummary.focus();};
 $('#queue-favorites').onclick=()=>saveGroupSelection('favorites');
 queuePicker.addEventListener('keydown',event=>{
  if(event.key==='Escape'&&queuePicker.open){event.preventDefault();queuePicker.open=false;queueSummary.focus();}
 });
 document.addEventListener('pointerdown',event=>{
  if(!queuePicker.contains(event.target))queuePicker.open=false;
 });
}
regionSelect.onchange=()=>{
 region=regionSelect.value;remember('region',region);restoreGroup(region);
 data=null;$('#chart').replaceChildren();$('#emergency').hidden=true;$('#my-group').hidden=true;
 $('#region').textContent=regionNames[region];$('#source').removeAttribute('href');
 $('#public-api').href='/api/v1/schedules?region='+region;
 $('#notice').textContent='Завантажуємо графік…';
 $('#emergency-check').textContent='';$('#updated').textContent='';
 void load();
};
const time=v=>v?new Date(v).toLocaleString('uk-UA',{timeZone:'Europe/Kyiv',dateStyle:'short',timeStyle:'short'}):'—';
const clock=slot=>`${String(Math.floor(slot/2)).padStart(2,'0')}:${slot%2?'30':'00'}`;
const setText=(selector,value)=>{const node=$(selector);if(node.textContent!==value)node.textContent=value;};

function renderMyGroup(dates, now, stale){
 const card=$('#my-group');
 card.hidden=!filter||filter==='favorites';
 if(card.hidden)return;
 setText('#my-group-title',`Моя черга · ${filter}`);
 const days=data.current?.days??[];
 const today=days.find(day=>day.date===dates[0])?.groups[filter]??[];
 const tomorrow=days.find(day=>day.date===dates[1])?.groups[filter]??[];
 if(data.scheduleStatus==='unpublished'&&!today.length){
  card.dataset.state='unknown';
  setText('#my-group-state','Графіка на сьогодні ще немає');
  setText('#my-group-next','');
  setText('#my-group-note','');
  return;
 }
 const index=Math.floor(currentSlot(now));
 const value=today[index];
 setText('#my-group-state',value===true?'За графіком світло є':value===false?'За графіком світла немає':'Немає даних на цей час');
 card.dataset.state=value===false?'off':value===true?'on':'unknown';
 const slots=[...Array.from({length:48},(_,i)=>today[i]??null),...tomorrow];
 let end=index+1;
 while(end<slots.length&&slots[end]===value)end++;
 let next='Наступний час поки невідомий';
 if(typeof value==='boolean'&&typeof slots[end]==='boolean'){
  const when=`${end>=48?'завтра ':''}о ${clock(end%48)}`;
  next=value?`Наступне відключення ${when}`:`Очікується світло ${when}`;
 }
 setText('#my-group-next',next);
 const retained=data.current?.retainedDates??[];
 setText('#my-group-note',data.emergency?.active?'Фактичні відключення можуть відрізнятися від графіка.':stale||retained.includes(dates[0])||(end>=48&&retained.includes(dates[1]))?'За збереженим графіком.':'');
}

function mobileIntervals(slots, previous, slot){
 const list=document.createElement('ul');list.className='mobile-intervals';
 for(let start=0;start<slots.length;){
  const value=slots[start];
  const changed=Boolean(previous&&previous[start]!==value);
  let end=start+1;
  while(end<slots.length&&slots[end]===value&&Boolean(previous&&previous[end]!==value)===changed)end++;
  {
   const label=value===null?'Немає даних':value?'Світло є':'Світла немає';
   const item=document.createElement('li');
   item.className=`interval-pill ${value===null?'unknown':value?'on':'off'}${changed?' interval-changed':''}`;
   const change=changed?(value===false?'Додано':value===true?'Скасовано':'Дані зникли'):'';
   const active=slot!==null&&slot>=start&&slot<end;
   if(active)item.classList.add('interval-current');
   const details=document.createElement('div');
   const range=document.createElement('strong');range.textContent=`${clock(start)} – ${clock(end)}`;
   const state=document.createElement('span');state.textContent=[label,active?'зараз':'',change].filter(Boolean).join(' · ');
   details.append(range,state);
   const duration=document.createElement('span');duration.className='interval-duration';
   duration.textContent=durationText((end-start)*30);
   item.append(details,duration);
   list.append(item);
  }
  start=end;
 }
 return list;
}

const outageTitle=warning=>warning.kind==='unplanned'?'Аварійні відключення':warning.kind==='mixed'?'Аварійні та екстрені відключення':'Екстрені відключення';

function renderEmergency(now){
 const warning=data.emergency;
 const banner=$('#emergency');
 banner.hidden=warning?.active!==true;
 const old=warning?.stale||connectionError||!Number.isFinite(Date.parse(warning?.checkedAt))||now-new Date(warning.checkedAt)>Math.max(300000,(data.api?.refreshIntervalSeconds||120)*3000);
 setText('#emergency-check',warning?.active!==true&&(warning?.active==null||old)?'Статус аварійних та екстрених відключень наразі не підтверджено.':'');
 if(warning?.active!==true)return;
 // Keep unchanged live-region text in place so polling does not repeatedly
 // announce the same emergency to screen-reader users.
 setText('#emergency-title',outageTitle(warning));
 setText('#emergency-message',warning.message||'Оператор повідомляє про екстрені відключення.');
 setText('#emergency-areas',warning.areas?.length?`Зазначені території: ${warning.areas.join('; ')}`:'');
 setText('#emergency-status',old?'Останнє збережене повідомлення. Актуальність зараз не підтверджено.':`Перевірено: ${time(warning.checkedAt)}`);
 $('#emergency-source').href=data.source;
}

function renderDay(date, today, now){
 const section=document.createElement('section');section.className='day-card';
 section.id=today?'today':'tomorrow';
 const heading=document.createElement('div');heading.className='day-heading';
 const title=document.createElement('h2');
 title.textContent=`${today?'Сьогодні':'Завтра'} · ${new Date(`${date}T12:00:00Z`).toLocaleDateString('uk-UA',{timeZone:'Europe/Kyiv',day:'numeric',month:'long'})}`;
 heading.append(title);
 const current=data.current?.days.find(d=>d.date===date);
 const retained=data.current?.retainedDates?.includes(date);
 const status=document.createElement('span');status.className='day-status'+(retained?' cached':'');
 status.textContent=retained?'Збережений графік':current?'':'Очікуємо публікацію';
 if(status.textContent)heading.append(status);
 section.append(heading);
 if(filter==='favorites'&&!favorites.some(group=>Object.hasOwn(current?.groups??{},group))&&current){
  const empty=document.createElement('p');empty.className='empty';empty.textContent='Оберіть черги над графіком.';section.append(empty);return section;
 }
 if(!current){
  const empty=document.createElement('p');empty.className='empty';
  empty.textContent=`Графік на ${today?'сьогодні':'завтра'} наразі недоступний.`;
  section.append(empty);return section;
 }
 const scroll=document.createElement('div');scroll.className='scroll';
 const chart=document.createElement('div');chart.className='day-chart';
 chart.classList.toggle('multiple-groups',!filter||filter==='favorites');
 scroll.append(chart);section.append(scroll);
 const previous=data.previous?.days.find(d=>d.date===date);
 const slot=today?currentSlot(now):0;
 const axis=document.createElement('div');axis.className='row axis-row';
 axis.innerHTML='<span class="axis-label">Група</span><div class="hours">'+Array.from({length:25},(_,i)=>`<span>${String(i).padStart(2,'0')}</span>`).join('')+`</div><span class="axis-label total">${today?'Залишилось без світла':'Всього без світла'}</span>`;
 chart.append(axis);
 const rows=document.createElement('div');rows.className='timeline-rows';chart.append(rows);
 for(const g of sortGroups(Object.keys(current.groups))){
  if(filter==='favorites'?!favorites.includes(g):filter&&g!==filter)continue;
  const slots=current.groups[g];
  const old=previous?.groups[g];const changed=old&&slots.some((v,i)=>v!==old[i]);
  const row=document.createElement('div');row.className='row';
  const title=document.createElement('span');title.className='group'+(changed?' changed-text':'');title.textContent=g;
  if(changed){const dot=document.createElement('span');dot.className='group-change-dot';dot.setAttribute('role','img');dot.setAttribute('aria-label','Графік змінено');title.append(dot);}
  row.append(title);
  const track=document.createElement('div');track.className='track';
  slots.forEach((v,i)=>{
   const cell=document.createElement('div');
   cell.className='cell '+(v===false?'off':v===null?'unknown':'')+(today&&i+1<=slot?' past':'')+(old&&old[i]!==v?' was':'');
   cell.title=`${date} · ${g} · ${clock(i)}–${clock(i+1)} · ${v===null?'Немає даних':v?'Світло є':'Світла немає'}${old&&old[i]!==v?' · Змінено':''}`;
   track.append(cell);
  });
  const changes=changedRanges(slots,old);
  for(const [index,{start,end,state}] of changes.entries()){
   const outline=document.createElement('span');outline.className='change-outline '+(state===false?'change-added':state===true?'change-restored':'change-unknown');
   if(changes[index-1]?.end===start)outline.classList.add('joins-left');
   if(changes[index+1]?.start===end)outline.classList.add('joins-right');
   outline.style.left=`${start/48*100}%`;outline.style.width=`${(end-start)/48*100}%`;
   outline.setAttribute('aria-hidden','true');track.append(outline);
  }
  row.append(track);
  const total=document.createElement('span');total.className='total';
  const remaining=slots.filter((_,i)=>i+1>slot);
  const offMinutes=Math.round(outageHours(slots,slot)*60);
  total.textContent=remaining.every(v=>v===null)?'немає даних':offMinutes?`${today?'ще ':''}${durationText(offMinutes)}${remaining.includes(null)?' + ?':''}`:remaining.includes(null)?'неповні дані':today?'далі без відкл.':'без відкл.';
  const intervals=mobileIntervals(slots,old,today?slot:null);
  row.append(total,intervals);
  if(!concept&&(!filter||filter==='favorites')&&intervals.childElementCount){
   const key=`${data.region}-${date}-${g}`;
   intervals.id=`intervals-${key}`;
   row.classList.add('has-details');
   const toggle=document.createElement('button');toggle.type='button';toggle.className='group-details';
   toggle.id='toggle-'+key;toggle.setAttribute('aria-controls',intervals.id);
   const update=()=>{
    const open=!collapsedRows.has(key);
    row.classList.toggle('expanded',open);
    toggle.setAttribute('aria-expanded',String(open));
    toggle.setAttribute('aria-label',`Інтервали черги ${g}`);
    toggle.textContent=open?'Сховати ▴':'Інтервали ▾';
   };
   toggle.addEventListener('click',()=>{
    const opening=collapsedRows.delete(key);
    if(!opening)collapsedRows.add(key);
    update();
    if(opening)settle(intervals);
   });
   update();row.append(toggle);
  }
  rows.append(row);
 }
 if(today&&rows.childElementCount){
  const overlay=document.createElement('div');overlay.className='row timeline-overlay';overlay.setAttribute('aria-hidden','true');
  const track=document.createElement('div');track.className='timeline-track';
  const line=document.createElement('div');line.className='now';line.style.left=`${slot/48*100}%`;
  track.append(line);overlay.append(track);rows.append(overlay);
 }
 return section;
}

function render(){
 if(!data)return;
 $('#region').textContent=regionNames[data.region]||data.region;$('#source').href=data.source;$('#public-api').href='/api/v1/schedules?region='+data.region;
 const now=new Date();const dates=scheduleDates(now);
 renderEmergency(now);
 const relevant=data.current?.days.some(day=>dates.includes(day.date));
 const stale=data.stale||!data.lastSuccess||now-new Date(data.lastSuccess)>Math.max(300000,(data.api?.refreshIntervalSeconds||120)*2500);
 const saved=stale||connectionError||Boolean(data.error);
 $('#notice').textContent=rateLimited?'Сервер просить зачекати. Повторимо перевірку автоматично.':
  relevant&&saved?'Показуємо збережений графік.':connectionError?'Не вдалося завантажити графік. Повторюємо спробу автоматично.':
  data.scheduleStatus==='unpublished'?'ДТЕК ще не опублікував графік на сьогодні.':data.error||'';
 renderMyGroup(dates,now,saved);
 setText('#jump-tomorrow',data.current?.days.some(day=>day.date===dates[1])?'Завтра':'Завтра · очікуємо');
 $('#updated').textContent=data.lastSuccess?`Дані отримано: ${time(data.lastSuccess)}`:'';
 const telegram=$('#telegram');
 telegram.hidden=!data.telegramEnabled;
 telegram.replaceChildren();
 if(data.telegramEnabled&&/^[A-Za-z0-9_]{5,32}$/.test(data.telegramUsername||'')){
  telegram.append('Отримуйте графік і сповіщення для своєї черги. ');
  const link=document.createElement('a');link.href=`https://t.me/${data.telegramUsername}`;link.target='_blank';link.rel='noopener';link.textContent='Відкрити бота ↗';telegram.append(link);
 }else if(data.telegramEnabled)telegram.textContent='Відкрийте Telegram-бота й виберіть свою групу для сповіщень.';
 const focused=document.activeElement?.closest('.group-details')?.getAttribute('aria-controls');
 const focusedGroup=document.activeElement?.matches('.group-details')?document.activeElement.id:null;
 $('#chart').replaceChildren(...dates.map((date,i)=>renderDay(date,i===0,now)));
 if(focusedGroup)document.getElementById(focusedGroup)?.focus({preventScroll:true});
 if(focused)document.querySelector(`[aria-controls="${CSS.escape(focused)}"]`)?.focus({preventScroll:true});
}
const minuteIndex=time=>Number(time.slice(0,2))*2+Number(time.slice(3))/30;
function expandDays(days=[]){
 return days.map(({date,schedules})=>({date,groups:Object.fromEntries(schedules.flatMap(profile=>{
  const slots=Array(48).fill(true);
  for(const [start,end] of profile.off)slots.fill(false,minuteIndex(start),minuteIndex(end));
  for(const [start,end] of profile.unknown??[])slots.fill(null,minuteIndex(start),minuteIndex(end));
  return profile.groups.map(group=>[group,slots]);
 }))}));
}
function refreshIn(ms){
 clearTimeout(refreshTimer);
 refreshTimer=setTimeout(load,ms+Math.random()*3000);
}
function savedSchedule(code){
 if(!isRegion(code))return null;
 try{
  const cached=JSON.parse(stored('offline-schedule:'+code)||'null');
  const dates=scheduleDates();
  return cached?.region===code&&cached.current?.days?.some(day=>dates.includes(day.date))?cached:null;
 }catch{return null;}
}
async function load(){
 const wait=retryUntil-Date.now();
 if(wait>0){refreshIn(wait);return;}
 const version=++requestVersion;
 let interval=30000;
 try{
  const params=new URLSearchParams();
  if(region)params.set('region',region);
  params.set('include','previous');
  const r=await fetch('/api/v1/schedules?'+params);
  if(version!==requestVersion)return;
  rateLimited=r.status===429;
  if(rateLimited){
   interval=Math.max(1000,(Number(r.headers.get('Retry-After'))||60)*1000);
   retryUntil=Date.now()+interval;
   throw Error('Rate limited');
  }
  if(!r.ok&&r.status!==503)throw Error('Schedule unavailable');
  const payload=await r.json();
  if(version!==requestVersion)return;
  const next={...payload,
   api:{refreshIntervalSeconds:payload.refreshIntervalSeconds,nextRefreshAt:payload.nextRefreshAt},
   current:payload.days?.length?{days:expandDays(payload.days),retainedDates:payload.retainedDates}:null,
   previous:payload.previousDays?.length?{days:expandDays(payload.previousDays)}:null,
   error:r.ok?payload.error:'Графік поки недоступний.'};
  if(r.status===503){
   const cached=savedSchedule(payload.region);
   if(cached){
    next.current=cached.current;
    next.previous=cached.previous;
    next.lastSuccess=cached.lastSuccess;
    next.stale=true;
   }
  }
  const nextCheck=Date.parse(payload.nextRefreshAt)-Date.now();
  if(Number.isFinite(nextCheck))interval=Math.max(30000,Math.min(nextCheck,120000));
  const legacy=!region;
  if(!region){region=next.region;regionSelect.value=region;}
  restoreGroup(region,legacy,next);
  if(r.ok&&next.current?.days?.length) {
   remember('offline-schedule:'+region,JSON.stringify(next));
   remember('offline-default-region',region);
  }
  const firstForRegion=!data;
  data=next;connectionError=false;render();
  if(firstForRegion)settle($('#chart'));
 }catch{
  if(version!==requestVersion)return;
  connectionError=true;
  if(!data){
   const cachedRegion=region||stored('offline-default-region');
   const cached=savedSchedule(cachedRegion);
   if(cached){
    region=cachedRegion;regionSelect.value=region;restoreGroup(region,false,cached);data=cached;
   }
  }
  if(data)render();else $('#notice').textContent=rateLimited?'Сервер просить зачекати. Повторимо перевірку автоматично.':'Не вдалося завантажити графік. Повторюємо спробу автоматично.';
 }finally{if(version===requestVersion)refreshIn(interval);}
}
load();setInterval(render,30000);
window.addEventListener('online',()=>void load());
if('serviceWorker' in navigator)navigator.serviceWorker.register('/sw.js').catch(()=>{});
