export function createTransportSelector({proxyUrl,healthUrl,retrySeconds=60,fetchImpl=fetch,now=Date.now}={}) {
  let next='direct', blockedUntil=0, health=proxyUrl?'checking':'disabled';
  return {
    async take(){
      if(!proxyUrl)return {name:'direct'};
      if(next==='direct'){next='vpn';return {name:'direct'};}
      if(now()<blockedUntil)return {name:'direct'};
      if(healthUrl){
        try {
          const response=await fetchImpl(healthUrl,{cache:'no-store',signal:AbortSignal.timeout(3000)});
          if(!response.ok)throw Error('VPN not ready');
          const status=await response.json();
          if(status.healthy!==true)throw Error('VPN not ready');
        } catch {
          health='unavailable';blockedUntil=now()+retrySeconds*1000;return {name:'direct'};
        }
      }
      health='ready';next='direct';return {name:'vpn',proxyUrl};
    },
    failed(route){if(route.name==='vpn'){health='unavailable';blockedUntil=now()+retrySeconds*1000;next='vpn';}},
    status(){return {vpnConfigured:Boolean(proxyUrl),vpn:health,retryAt:blockedUntil>now()?new Date(blockedUntil).toISOString():null};}
  };
}

export function dtekPollInterval(selector, readySeconds, fallbackSeconds, pauseUntil=0, now=Date.now()){
  const interval=selector.status().vpn==='ready'?readySeconds:fallbackSeconds;
  return Math.max(interval,Math.ceil((pauseUntil-now)/1000));
}

export class DtekAccessError extends Error {
  constructor(response, now=Date.now()){
    super(`DTEK returned HTTP ${response.status}`);
    this.status=response.status;
    const value=response.headers.get('Retry-After')?.trim()??'';
    const until=/^\d+$/.test(value)?now+Number(value)*1000:Date.parse(value);
    this.retryAt=Number.isFinite(until)?Math.max(now+300000,until):now+300000;
  }
}
