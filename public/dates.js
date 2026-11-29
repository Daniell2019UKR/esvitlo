const kyivDate = new Intl.DateTimeFormat('en-CA', {timeZone: 'Europe/Kyiv'});

export const dateInKyiv = (now = new Date()) => kyivDate.format(now);

export function scheduleDates(now = new Date()) {
  const today = dateInKyiv(now);
  // Calendar arithmetic avoids skipping/repeating a day at DST transitions.
  const next = new Date(`${today}T12:00:00Z`);
  next.setUTCDate(next.getUTCDate() + 1);
  return [today, next.toISOString().slice(0, 10)];
}

export function currentSlot(now = new Date()) {
  const parts = new Intl.DateTimeFormat('en-GB', {
    timeZone: 'Europe/Kyiv', hour: '2-digit', minute: '2-digit', hourCycle: 'h23'
  }).format(now).split(':').map(Number);
  return parts[0] * 2 + parts[1] / 30;
}

export function outageHours(slots, slot = 0) {
  return slots.reduce((sum, value, i) => sum + (value === false ? Math.max(0, Math.min(1, i + 1 - slot)) / 2 : 0), 0);
}

export function durationText(minutes) {
  const hours = Math.floor(minutes / 60), remainder = minutes % 60;
  if (!hours) return `${remainder} хв`;
  return remainder ? `${hours} год ${remainder} хв` : `${hours} год`;
}

export function changedRanges(slots, previous) {
  const ranges=[];
  if(!previous)return ranges;
  for(let start=0;start<slots.length;){
    if(slots[start]===previous[start]){start++;continue;}
    let end=start+1;
    while(end<slots.length&&slots[end]===slots[start]&&slots[end]!==previous[end])end++;
    ranges.push({start,end,state:slots[start]});
    start=end;
  }
  return ranges;
}
