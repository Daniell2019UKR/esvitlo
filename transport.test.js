import test from 'node:test';
import assert from 'node:assert/strict';
import {createTransportSelector,dtekPollInterval,DtekAccessError} from './transport.js';

test('healthy transports alternate direct then VPN',async()=>{
 const selector=createTransportSelector({proxyUrl:'http://vpn',healthUrl:'http://health',fetchImpl:async()=>Response.json({healthy:true})});
 assert.deepEqual((await Promise.all([selector.take(),selector.take()])).map(route=>route.name),['direct','vpn']);
 assert.equal((await selector.take()).name,'direct');
 assert.equal((await selector.take()).name,'vpn');
});
test('VPN outage uses only direct requests, with cooldown before health probes and recovery',async()=>{
 let instant=0,healthy=false,probes=0;
 const selector=createTransportSelector({proxyUrl:'http://vpn',healthUrl:'http://health',now:()=>instant,fetchImpl:async()=>{probes++;return Response.json({healthy},{status:healthy?200:503});}});
 assert.equal(dtekPollInterval(selector,60,180),180);
 assert.equal((await selector.take()).name,'direct');
 assert.equal((await selector.take()).name,'direct');
 assert.equal(probes,1);
 instant=1000;
 assert.equal((await selector.take()).name,'direct');
 assert.equal(probes,1);
 healthy=true;instant=60001;
 const route=await selector.take();assert.equal(route.name,'vpn');
 assert.equal(dtekPollInterval(selector,60,180),60);
 selector.failed(route);
 assert.equal(dtekPollInterval(selector,60,180),180);
 assert.equal((await selector.take()).name,'direct');
 assert.equal(probes,2);
 instant+=60001;
 assert.equal((await selector.take()).name,'vpn');
 assert.equal(dtekPollInterval(selector,60,180),60);
});

test('operator pause takes precedence over the healthy polling interval',async()=>{
 const now=Date.parse('2026-11-29T10:00:00Z');
 const selector=createTransportSelector({proxyUrl:'http://vpn'});
 await selector.take();
 await selector.take();
 for(const value of ['600','Sun, 29 Nov 2026 10:10:00 GMT']){
  const response=new Response(null,{status:429,headers:{'Retry-After':value}});
  const refusal=new DtekAccessError(response,now);
  assert.equal(dtekPollInterval(selector,60,180,refusal.retryAt,now),600);
 }
 const refusal=new DtekAccessError(new Response(null,{status:403}),now);
 assert.equal(dtekPollInterval(selector,60,180,refusal.retryAt,now),300);
});
