import {brandSvg} from './public/brand/mark.js';
import {currentSlot, dateInKyiv, outageHours, durationText, changedRanges, scheduleDates} from './public/dates.js';

import {regionNames} from './public/regions.js';
const escape=value=>String(value??'').replace(/[&<>"']/g,char=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[char]));
const clock=slot=>`${String(Math.floor(slot/2)).padStart(2,'0')}:${slot%2?'30':'00'}`;

export function buildScheduleHtml({day,previousDay,selectedGroups=[],region='o',now=new Date(),emergency=null}) {
 if(!day?.date||!day.groups) throw Error('Schedule image requires a published day');
 const today=day.date===dateInKyiv(now);
 const slot=today?currentSlot(now):0;
 const selected=Object.entries(day.groups).filter(([group])=>!selectedGroups.length||selectedGroups.includes(group));
 if(!selected.length) throw Error('Schedule image has no matching groups');
 const rows=selected.map(([group,values])=>{
  const slots=Array.from({length:48},(_,i)=>typeof values?.[i]==='boolean'?values[i]:null);
  const old=previousDay?.groups?.[group];
  const changed=Boolean(old&&slots.some((value,i)=>value!==old[i]));
  const remaining=slots.filter((_,i)=>i+1>slot);
  const offMinutes=Math.round(outageHours(slots,slot)*60);
  const total=remaining.every(value=>value===null)?'немає даних':offMinutes?`${today?'ще ':''}${durationText(offMinutes)}${remaining.includes(null)?' + ?':''}`:remaining.includes(null)?'неповні дані':'без відкл.';
  return `<div class="row"><b class="group${changed?' changed':''}">${escape(group)}${changed?' •':''}</b><div class="track">${slots.map((value,i)=>`<div class="cell ${value===false?'off':value===null?'unknown':'on'}${today&&i+1<=slot?' past':''}${old&&old[i]!==value?' was':''}" title="${clock(i)}–${clock(i+1)}"></div>`).join('')}${changedRanges(slots,old).map(({start,end,state})=>`<span class="change-outline ${state===false?'change-added':state===true?'change-restored':'change-unknown'}" style="left:${start/48*100}%;width:${(end-start)/48*100}%"></span>`).join('')}${today?`<div class="now" style="left:${slot/48*100}%"></div>`:''}</div><span class="total">${escape(total)}</span></div>`;
 }).join('');
 const date=new Date(`${day.date}T12:00:00Z`).toLocaleDateString('uk-UA',{timeZone:'Europe/Kyiv',weekday:'long',day:'numeric',month:'long'});
 const emergencyText=emergency?.active?(emergency.text||emergency.message||'Діють екстрені відключення. Плановий графік може не діяти.'):' Під час аварійних та екстрених відключень графік може не діяти.';
 return `<!doctype html><html lang="uk"><meta charset="utf-8"><style>
 *{box-sizing:border-box}body{margin:0;background:#101725;color:#f0f4f9;font-family:Arial,system-ui,sans-serif}.image{padding:36px;width:1080px}.brand{display:flex;align-items:center;gap:8px;font-size:25px;font-weight:800;color:#53e78d;border-bottom:1px solid #354157;padding-bottom:22px}h1{font-size:34px;margin:24px 0 10px}.date{color:#a9b4c4;font-size:22px;margin-bottom:28px}.row{display:grid;grid-template-columns:72px 1fr 200px;gap:12px;align-items:center;margin-bottom:9px}.group{font-size:23px}.group.changed{color:#53e78d}.track{display:grid;grid-template-columns:repeat(48,1fr);height:44px;position:relative}.cell{background:#203d30;border-right:1px solid #101725}.cell:nth-child(2n){border-right:2px solid #101725}.off{background:#f14550}.unknown{background:#303a49}.past{opacity:.4}.change-outline{position:absolute;top:0;bottom:0;border:3px solid var(--change-color,#57ff8d);border-radius:4px;pointer-events:none;z-index:2}.change-added,.interval-pill.off.interval-changed{--change-color:#ff727d}.change-restored{--change-color:#57ff8d}.change-unknown,.interval-pill.unknown.interval-changed{--change-color:#aab6c6}.now{position:absolute;top:-7px;bottom:-7px;width:2px;background:#53e78d}.total{text-align:right;font-size:18px;color:#b3bdcc}.hours{position:relative;height:24px;margin-bottom:8px;color:#9aa7b9;font-size:12px}.hours span{position:absolute;transform:translateX(-50%)}.hours span:first-child{transform:none}.hours span:last-child{transform:translateX(-100%)}.legend{display:flex;gap:21px;flex-wrap:wrap;color:#a9b4c4;margin-top:26px;font-size:16px}.legend span{display:flex;gap:7px;align-items:center}.legend i{display:inline-block;height:18px;width:18px;border-radius:4px}.foot{margin-top:24px;color:#97a2b4;font-size:15px;line-height:1.6}.emergency{background:#571d28;border:1px solid #ee5c69;padding:16px;margin:18px 0;color:#ffe2e5;font-size:19px;line-height:1.5}
 </style><div class="image"><div class="brand">${brandSvg({size:34})} єСвітло · Графік відключень</div><h1>${escape(regionNames[region]||region)}</h1><div class="date">${today?'Сьогодні':'Графік'} · ${escape(date)}</div>${emergency?.active?`<div class="emergency">⚠ ${escape(emergencyText)}</div>`:''}<div class="row"><span></span><div class="hours">${Array.from({length:25},(_,i)=>`<span style="left:${i/24*100}%">${String(i).padStart(2,'0')}</span>`).join('')}</div><span></span></div>${rows}<div class="legend"><span><i class="off"></i>Світла немає</span><span><i style="background:#203d30"></i>Світло є</span><span><i class="unknown"></i>Немає даних</span><span><i class="change-added" style="border:3px solid var(--change-color)"></i>Додано відключення</span><span><i class="change-restored" style="border:3px solid var(--change-color)"></i>Скасовано відключення</span><span><i class="change-unknown" style="border:3px solid var(--change-color)"></i>Дані зникли</span></div><div class="foot">Станом на ${escape(now.toLocaleString('uk-UA',{timeZone:'Europe/Kyiv',dateStyle:'short',timeStyle:'short'}))} · Час київський.<br>Дані оператора мережі.${emergency?.active?'':escape(emergencyText)}<br><strong style="color:#48df87">Сформовано в t.me/dtekschedule_bot</strong></div></div></html>`;
}

export function buildIntervalCardsHtml({day,previousDay,selectedGroups=[],region='o',now=new Date(),emergency=null}){
 if(!day?.date||!day.groups)throw Error('Schedule image requires a published day');
 const [today,tomorrow]=scheduleDates(now);
 const dayTitle=day.date===today?'Сьогодні':day.date===tomorrow?'Завтра':'Графік';
 const current=day.date===today?currentSlot(now):-1;
 const groups=Object.entries(day.groups).filter(([group])=>!selectedGroups.length||selectedGroups.includes(group));
 if(!groups.length)throw Error('Schedule image has no matching groups');
 const sections=groups.map(([group,values])=>{
  const old=previousDay?.groups?.[group];
  const slots=Array.from({length:48},(_,i)=>typeof values?.[i]==='boolean'?values[i]:null);
  const cards=[];
  for(let start=0;start<slots.length;){
   const value=slots[start];
   const changed=Boolean(old&&old[start]!==value);
   let end=start+1;
   while(end<slots.length&&slots[end]===value&&Boolean(old&&old[end]!==value)===changed)end++;
   const active=start<=current&&current<end;
   const tone=value===null?'unknown':value?'on':'off';
   const label=value===null?'Немає даних':value?'Світло є':'Світла немає';
   const change=value===null?'Дані зникли':value?'Скасовано відключення':'Додано відключення';
   cards.push(`<div class="card ${tone}${changed?' changed':''}${active?' current':''}"><div><strong>${clock(start)}–${clock(end)}</strong><div class="state">${label}${active?' · зараз':''}${changed?' · '+change:''}</div></div><span class="duration">${durationText((end-start)*30)}</span></div>`);
   start=end;
  }
  return `<section><h2>Черга ${escape(group)}</h2>${cards.join('')}</section>`;
 }).join('');
 const notice=emergency?.active?`<p class="warning">⚠ ${emergency.stale?'Збережене повідомлення. ':''}${escape(emergency.text||emergency.message||'Плановий графік може не діяти.')}</p>`:'';
 return `<!doctype html><html lang="uk"><meta charset="utf-8"><style>
 *{box-sizing:border-box}body{margin:0;background:#101725;color:#f0f4f9;font-family:Arial,system-ui,sans-serif}
 .image{width:640px;padding:28px}.image.multiple{width:1000px}
 .brand{display:flex;align-items:center;gap:8px;color:#67e7a0;font-size:22px;font-weight:700;border-bottom:1px solid #354157;padding-bottom:14px}
 h1{font-size:31px;margin:20px 0 6px}.date{margin:0;color:#b6c5d5;font-size:19px}
 .groups{display:grid;gap:18px}.multiple .groups{grid-template-columns:repeat(2,minmax(0,1fr))}
 h2{margin:18px 0 10px;font-size:20px}.card{display:flex;align-items:center;justify-content:space-between;gap:10px;margin-bottom:6px;padding:10px 14px;border-radius:12px;border:2px solid transparent}
 .on{background:#203a30;color:#d6f5e2;--accent:#57ff8d}.off{background:#512630;color:#ffd4d7;--accent:#ff727d}.unknown{background:#303a49;color:#d6deea;--accent:#aab6c6}
 .card strong{font-size:23px;font-variant-numeric:tabular-nums}.state{font-size:16px;margin-top:3px}.duration{white-space:nowrap;font-size:16px;opacity:.9}
 .current{border-color:currentColor}.changed{border-color:var(--accent)}
 .warning{padding:13px;background:#512630;color:#ffd4d7;border-radius:12px;font-size:17px;overflow-wrap:anywhere}
 .foot{margin:16px 0 0;border-top:1px solid #354157;padding-top:12px;color:#a9b4c4;font-size:14px;line-height:1.4}
 </style><div class="image${groups.length>1?' multiple':''}"><div class="brand">${brandSvg({size:26})} єСвітло</div><h1>${escape(regionNames[region]||region)}</h1><p class="date">${dayTitle} · ${escape(day.date.split('-').reverse().join('-'))}</p>${notice}<div class="groups">${sections}</div><p class="foot">Час київський. Під час аварійних та екстрених відключень графік може не діяти.</p></div></html>`;
}

export async function renderScheduleImage(options) {
 const {chromium}=await import('playwright');
 const browser=await chromium.launch({headless:true,...(process.env.CHROMIUM_PATH?{executablePath:process.env.CHROMIUM_PATH}:{})});
 try {
  const page=await browser.newPage({viewport:{width:1080,height:900},deviceScaleFactor:1});
  // Images are rendered only from the saved schedule; block every external request.
  await page.route('**/*',route=>route.abort());
  const cards=options.view==='cards';
  await page.setContent(cards?buildIntervalCardsHtml(options):buildScheduleHtml(options),{waitUntil:'load'});
  const image=page.locator('.image');
  if(cards&&(await image.boundingBox()).height>8000)return null;
  return await image.screenshot({type:'png'});
 } finally {await browser.close();}
}
