export function createTransportSelector({proxyUrl,healthUrl,openvpnUrl,openvpnHealthUrl,retrySeconds=60,fetchImpl=fetch,now=Date.now}={}) {
  const direct={name:'direct'};
  const proxies=[
    {name:'openvpn',proxyUrl:openvpnUrl,healthUrl:openvpnHealthUrl},
    {name:'vpn',proxyUrl,healthUrl}
  ].filter(route=>route.proxyUrl).map(route=>({...route,ready:false,blockedUntil:0}));
  const routes=[direct,...proxies];
  let next=0;
  return {
    async take(){
      while(true){
        const route=routes[next];
        next=(next+1)%routes.length;
        if(route===direct)return direct;
        if(now()<route.blockedUntil)continue;
        try {
          if(route.healthUrl){
            const response=await fetchImpl(route.healthUrl,{cache:'no-store',signal:AbortSignal.timeout(3000)});
            if(!response.ok||(await response.json()).healthy!==true)throw Error('VPN not ready');
          }
          route.ready=true;
          route.blockedUntil=0;
          return {name:route.name,proxyUrl:route.proxyUrl};
        } catch {
          route.ready=false;
          route.blockedUntil=now()+retrySeconds*1000;
        }
      }
    },
    status(){
      const blocked=proxies.filter(route=>route.blockedUntil>now());
      const vpn=proxies.length===0?'disabled':blocked.length?'unavailable':proxies.every(route=>route.ready)?'ready':'checking';
      return {vpnConfigured:proxies.length>0,vpn,retryAt:blocked.length?new Date(Math.min(...blocked.map(route=>route.blockedUntil))).toISOString():null};
    }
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
