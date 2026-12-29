/*! @stet/dsh-cjk browser client — generated from src/client.js by build-client.mjs; do not edit by hand. */
var StetCjkClientBundle=(function(e){Object.defineProperty(e,Symbol.toStringTag,{value:`Module`});var t=`/api/stet-cjk`,n=`stet:cjk:prefs:v2`,r=2e3,i=64,a=16,o=/[\u3400-\u4DBF\u4E00-\u9FFF\uF900-\uFAFF]|\uD840[\uDC00-\uDFFF]|[\uD841-\uD868][\uDC00-\uDFFF]|\uD869[\uDC00-\uDEDF]/;function s(e){return typeof e==`string`&&e.length>0&&o.test(e)}function c(e){if(!e)return!1;let t=e.codePointAt(0);return t===void 0?!1:t>=13312&&t<=19903||t>=19968&&t<=40959||t>=63744&&t<=64255||t>=131072&&t<=195103}var l=Object.freeze({ā:1,ē:1,ī:1,ō:1,ū:1,ǖ:1,Ā:1,Ē:1,Ī:1,Ō:1,Ū:1,Ǖ:1,á:2,é:2,í:2,ó:2,ú:2,ǘ:2,Á:2,É:2,Í:2,Ó:2,Ú:2,Ǘ:2,ǎ:3,ě:3,ǐ:3,ǒ:3,ǔ:3,ǚ:3,Ǎ:3,Ě:3,Ǐ:3,Ǒ:3,Ǔ:3,Ǚ:3,à:4,è:4,ì:4,ò:4,ù:4,ǜ:4,À:4,È:4,Ì:4,Ò:4,Ù:4,Ǜ:4}),u=new Set([`a`,`e`,`i`,`o`,`u`,`ü`,`A`,`E`,`I`,`O`,`U`,`Ü`]);function d(e){if(typeof e!=`string`||!e)return null;let t=e.match(/[1-5]/);if(t){let e=Number(t[0]);return e===5?0:e}for(let t of e)if(l[t]!==void 0)return l[t];for(let t of e)if(u.has(t))return 0;return null}var f=Object.freeze({enabled:!0,pinyin:!0,tones:!0,llmFallback:!0});function p(e){if(!e)return{...f};try{let t=e.getItem(n);if(!t)return{...f};let r=JSON.parse(t);return!r||typeof r!=`object`?{...f}:{enabled:r.enabled!==!1,pinyin:r.pinyin!==!1,tones:r.tones!==!1,llmFallback:r.llmFallback!==!1}}catch{return{...f}}}function m(e,t=globalThis.document){let n=t?.documentElement;n&&n.dataset&&(n.dataset.stetCjkEnabled=e.enabled?`on`:`off`,n.dataset.stetCjkPinyin=e.pinyin?`on`:`off`,n.dataset.stetCjkTones=e.tones?`on`:`off`)}function h(){try{return typeof window<`u`?window.localStorage:null}catch{return null}}function g({apiPath:e=t,fetchImpl:o=null,storage:c=void 0,doc:l=null,batchDelayMs:u=a,headers:d=null}={}){let f=c===void 0?h():c,g=l??(typeof document<`u`?document:null),_=p(f);m(_,g);let v=new Set,y=new Set,b=new Map,x=new Map,S=new Map,C=null,w=0;function T(){return typeof o==`function`?o:typeof globalThis.fetch==`function`?globalThis.fetch:null}function E(e,t){if(b.has(e)&&b.delete(e),b.set(e,t),b.size>r){let e=b.keys().next().value;e!==void 0&&b.delete(e)}}function D(e){let t=b.get(e);return t?(b.delete(e),b.set(e,t),t):null}function O(e){return x.get(e)||null}function k(e){let t={};for(let n of Array.from(String(e||``)))x.has(n)&&(t[n]=x.get(n));return t}async function A(t,n){let r=T();if(!r)return{ok:!1,error:{code:`no_fetch`,message:`fetch unavailable`}};let i=await r(e,{method:`POST`,headers:{"Content-Type":`application/json`,Accept:`application/json`,...typeof d==`function`?d():d||{}},credentials:`same-origin`,body:JSON.stringify({method:t,params:n})});if(i.status===404||i.status===405)return w=Date.now()+3e4,{ok:!1,error:{code:`not_found`,message:`HTTP ${i.status}`}};let a=null;try{a=await i.json()}catch{a=null}return!i.ok||!a||typeof a!=`object`?{ok:!1,error:{code:`http_error`,message:`HTTP ${i.status}`}}:a}async function j(){if(C=null,S.size===0)return;let e=Array.from(S.entries());if(S.clear(),Date.now()<w)for(let[,t]of e)for(let e of t)e(null);else for(let t=0;t<e.length;t+=i){let n=e.slice(t,t+i),r=n.map(([e])=>e);try{let e=await A(`annotate`,{texts:r});if(e?.ok===!0&&e.value&&Array.isArray(e.value.results)){let t=e.value.chars&&typeof e.value.chars==`object`?e.value.chars:{};for(let[e,n]of Object.entries(t))n&&typeof n==`object`&&x.set(e,{pinyin:Array.isArray(n.pinyin)?n.pinyin:[],english:Array.isArray(n.english)?n.english:[]});for(let t=0;t<n.length;t+=1){let[r,i]=n[t],a=e.value.results[t]||null;a&&E(r,a);for(let e of i)e(a)}}else for(let[,e]of n)for(let t of e)t(null)}catch{for(let[,e]of n)for(let t of e)t(null)}}}function M(e){if(!s(e))return Promise.resolve(null);let t=D(e);return t?Promise.resolve(t):Date.now()<w?Promise.resolve(null):new Promise(t=>{let n=S.get(e);n||(n=[],S.set(e,n)),n.push(t),C===null&&(C=setTimeout(()=>{j()},u))})}function N(e){if(e){for(let t of Array.from(b.keys()))t.includes(e)&&b.delete(t);for(let t of y)try{t(e)}catch{}}}async function P(e,{context:t=``,force:n=!1}={}){let r=await A(`gloss_fallback`,{word:e,context:t,force:n});return r?.ok===!0&&r.value?(r.value.available&&N(e),r.value):{available:!1,reason:r?.error?.code||`error`,message:r?.error?.message||`Fallback lookup failed.`}}async function F({word:e,pinyin:t=``,gloss:n}){let r=await A(`pin_override`,{word:e,pinyin:t,gloss:n});return r?.ok===!0&&r.value?(N(e),{ok:!0,value:r.value}):{ok:!1,error:r?.error?.message||`Could not pin override.`}}async function I(e,t=`llm`){let n=await A(`clear_fallback`,{word:e,scope:t});return n?.ok===!0?(N(e),{ok:!0,value:n.value}):{ok:!1,error:n?.error?.message||`Could not clear gloss.`}}function L(){return{..._}}function R(e){if(_={enabled:e.enabled===void 0?_.enabled:!!e.enabled,pinyin:e.pinyin===void 0?_.pinyin:!!e.pinyin,tones:e.tones===void 0?_.tones:!!e.tones,llmFallback:e.llmFallback===void 0?_.llmFallback:!!e.llmFallback},m(_,g),f)try{f.setItem(n,JSON.stringify(_))}catch{}for(let e of v)try{e(L())}catch{}return L()}function z(e){return v.add(e),()=>v.delete(e)}function B(e){return y.add(e),()=>y.delete(e)}function V(){w=0}return{getCached:D,getCharInfo:O,getCharsSnapshot:k,requestAnnotation:M,requestFallbackGloss:P,pinOverride:F,clearFallback:I,getPrefs:L,setPrefs:R,subscribePrefs:z,subscribeLexicon:B,invalidateWord:N,resetUnavailableBackoff:V}}var _=null;function v(e){return _||=g(e),_}var y=`stet-cjk-styles`,b=`
/* --- Pitch-height 4-tone palette (ported verbatim from the-big-learn) ---
   tone 1 (ˉ) yellow · tone 2 (ˊ) lime · tone 3 (ˇ) blue · tone 4 (ˋ) red */
:root {
  --stet-cjk-tone-1: rgb(202, 138, 4);
  --stet-cjk-tone-2: rgb(77, 124, 15);
  --stet-cjk-tone-3: rgb(29, 78, 216);
  --stet-cjk-tone-4: rgb(185, 28, 28);
}
body[data-ds-dark-theme],
html.dark {
  --stet-cjk-tone-1: rgb(250, 204, 21);
  --stet-cjk-tone-2: rgb(163, 230, 53);
  --stet-cjk-tone-3: rgb(96, 165, 250);
  --stet-cjk-tone-4: rgb(248, 113, 113);
}

/* --- Native <ruby> rendering (Console, Inbox, Memome, Margin Cards, DSH Chat, serve) --- */
.stet-cjk-word {
  display: inline-flex;
  align-items: baseline;
  border-radius: 3px;
  cursor: pointer;
  transition: background-color 120ms ease;
  padding: 0 1.5px;
}
html[data-stet-cjk-enabled="off"] .stet-cjk-word {
  cursor: inherit;
  padding: 0;
}
html:not([data-stet-cjk-enabled="off"]) .stet-cjk-word:hover {
  background-color: color-mix(in srgb, var(--dsw-alias-state-business-primary, rgb(212, 175, 55)) 22%, transparent);
}
html:not([data-stet-cjk-enabled="off"]) .stet-cjk-word--selected {
  background-color: color-mix(in srgb, var(--dsw-alias-state-business-primary, rgb(212, 175, 55)) 32%, transparent);
}
.stet-cjk-word:focus-visible {
  outline: 1.5px solid var(--dsw-alias-state-business-primary, rgb(212, 175, 55));
  outline-offset: 2px;
}

ruby.stet-cjk-ruby {
  ruby-position: over;
  -webkit-ruby-position: before;
  ruby-align: center;
  line-height: 2.3;
}
:where(ruby.stet-cjk-ruby > rt) {
  font-family: var(--dsw-font-family, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif);
  font-size: max(0.72em, 11.5px);
  line-height: 1.3;
  font-weight: 500;
  letter-spacing: 0.01em;
  padding: 0 1px;
  color: var(--dsw-alias-label-tertiary, rgb(148, 144, 134));
  user-select: none;
  -webkit-user-select: none;
}
html[data-stet-cjk-enabled="off"] ruby.stet-cjk-ruby > rt,
html[data-stet-cjk-pinyin="off"] ruby.stet-cjk-ruby > rt {
  display: none;
}
html[data-stet-cjk-enabled="off"] ruby.stet-cjk-ruby,
html[data-stet-cjk-pinyin="off"] ruby.stet-cjk-ruby {
  line-height: inherit;
}

/* --- CodeMirror 6 inline Decoration.mark ruby (zero cursor jump, IME & trace safe) --- */
html:not([data-stet-cjk-enabled="off"]):not([data-stet-cjk-pinyin="off"]) .cm-line.stet-cjk-cm-line {
  padding-top: 1.25em;
}
.stet-cjk-cm-word {
  border-radius: 3px;
  transition: background-color 120ms ease;
}
html:not([data-stet-cjk-enabled="off"]) .stet-cjk-cm-word:hover {
  background-color: color-mix(in srgb, var(--dsw-alias-state-business-primary, rgb(212, 175, 55)) 22%, transparent);
}
html:not([data-stet-cjk-enabled="off"]) .stet-cjk-cm-word--selected {
  background-color: color-mix(in srgb, var(--dsw-alias-state-business-primary, rgb(212, 175, 55)) 32%, transparent);
}
html:not([data-stet-cjk-enabled="off"]):not([data-stet-cjk-pinyin="off"]) .stet-cjk-cm-char {
  position: relative;
  padding: 0 0.24em;
}
:where(html:not([data-stet-cjk-enabled="off"]):not([data-stet-cjk-pinyin="off"]) .stet-cjk-cm-char[data-py]::before) {
  content: attr(data-py);
  position: absolute;
  left: 50%;
  bottom: calc(100% + 1px);
  transform: translateX(-50%);
  font-family: var(--dsw-font-family, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif);
  font-size: max(0.72em, 11.5px);
  line-height: 1.15;
  font-weight: 500;
  letter-spacing: 0.01em;
  white-space: nowrap;
  color: var(--dsw-alias-label-tertiary, rgb(148, 144, 134));
  pointer-events: none;
  user-select: none;
  -webkit-user-select: none;
}

/* --- Tone color application (always beats base :where() color in light & dark themes) --- */
html:not([data-stet-cjk-tones="off"]) .stet-cjk-tone-1,
html:not([data-stet-cjk-tones="off"]) .stet-cjk-cm-char[data-tone="1"]::before {
  color: var(--stet-cjk-tone-1);
}
html:not([data-stet-cjk-tones="off"]) .stet-cjk-tone-2,
html:not([data-stet-cjk-tones="off"]) .stet-cjk-cm-char[data-tone="2"]::before {
  color: var(--stet-cjk-tone-2);
}
html:not([data-stet-cjk-tones="off"]) .stet-cjk-tone-3,
html:not([data-stet-cjk-tones="off"]) .stet-cjk-cm-char[data-tone="3"]::before {
  color: var(--stet-cjk-tone-3);
}
html:not([data-stet-cjk-tones="off"]) .stet-cjk-tone-4,
html:not([data-stet-cjk-tones="off"]) .stet-cjk-cm-char[data-tone="4"]::before {
  color: var(--stet-cjk-tone-4);
}

/* --- Floating Speech-Bubble Popover (portaled to document.body) --- */
.stet-cjk-popover {
  position: fixed;
  z-index: 9999;
  min-width: 196px;
  max-width: 310px;
  padding: 9px 12px;
  border-radius: var(--dsw-radius-md, 8px);
  background: var(--dsw-alias-bg-layer-2, rgb(28, 27, 25));
  color: var(--dsw-alias-label-primary, rgb(246, 243, 236));
  border: 1px solid var(--dsw-alias-border-l2, rgba(212, 175, 55, 0.22));
  box-shadow: 0 12px 28px -6px rgba(0, 0, 0, 0.38), 0 4px 10px -2px rgba(0, 0, 0, 0.22);
  font-family: var(--dsw-font-family, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif);
  font-size: 13px;
  line-height: 1.45;
  text-align: left;
  box-sizing: border-box;
}
.stet-cjk-popover::before {
  content: "";
  position: absolute;
  left: var(--stet-cjk-arrow-x, 50%);
  bottom: -6px;
  width: 10px;
  height: 10px;
  background: var(--dsw-alias-bg-layer-2, rgb(28, 27, 25));
  border-right: 1px solid var(--dsw-alias-border-l2, rgba(212, 175, 55, 0.22));
  border-bottom: 1px solid var(--dsw-alias-border-l2, rgba(212, 175, 55, 0.22));
  transform: translateX(-5px) rotate(45deg);
}
.stet-cjk-popover[data-placement="below"]::before {
  bottom: auto;
  top: -6px;
  border-right: 0;
  border-bottom: 0;
  border-left: 1px solid var(--dsw-alias-border-l2, rgba(212, 175, 55, 0.22));
  border-top: 1px solid var(--dsw-alias-border-l2, rgba(212, 175, 55, 0.22));
}

.stet-cjk-pop-word {
  padding-bottom: 7px;
  margin-bottom: 7px;
  border-bottom: 1px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.08));
}
.stet-cjk-pop-head {
  display: flex;
  align-items: baseline;
  flex-wrap: wrap;
  gap: 7px;
}
.stet-cjk-pop-hanzi {
  font-family: "Songti SC", "Noto Serif SC", "PingFang SC", Georgia, serif;
  font-size: 27px;
  font-weight: 500;
  letter-spacing: 0.03em;
  line-height: 1.2;
}
:where(.stet-cjk-pop-py) {
  font-size: 13.5px;
  font-weight: 500;
  color: var(--dsw-alias-label-tertiary, rgb(148, 144, 134));
}
.stet-cjk-pop-gloss {
  margin-top: 3px;
  font-size: 13px;
  color: var(--dsw-alias-label-primary, rgb(246, 243, 236));
}
.stet-cjk-pop-muted {
  font-size: 11.5px;
  font-style: italic;
  color: var(--dsw-alias-label-tertiary, rgb(148, 144, 134));
}
.stet-cjk-pop-provRow {
  margin-top: 5px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  flex-wrap: wrap;
}
.stet-cjk-pop-prov {
  font-size: 9.5px;
  text-transform: uppercase;
  letter-spacing: 0.05em;
  color: var(--dsw-alias-label-tertiary, rgb(148, 144, 134));
}
.stet-cjk-pop-prov--llm {
  color: var(--dsw-alias-state-business-primary, rgb(212, 175, 55));
}
.stet-cjk-pop-actions {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}
.stet-cjk-pop-btn {
  border: 0;
  box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.16));
  background: transparent;
  color: var(--dsw-alias-label-secondary, rgb(196, 190, 178));
  border-radius: 4px;
  padding: 1px 6px;
  font: inherit;
  font-size: 10.5px;
  cursor: pointer;
  line-height: 1.5;
}
.stet-cjk-pop-btn:hover:not(:disabled) {
  background: var(--dsw-alias-interactive-bg-hover, rgba(255, 255, 255, 0.08));
  color: var(--dsw-alias-label-primary, rgb(246, 243, 236));
}
.stet-cjk-pop-btn[aria-pressed="true"] {
  background: color-mix(in srgb, var(--dsw-alias-state-business-primary, rgb(212, 175, 55)) 20%, transparent);
  color: var(--dsw-alias-label-primary, rgb(246, 243, 236));
}
.stet-cjk-pop-btn:disabled {
  opacity: 0.45;
  cursor: default;
}

.stet-cjk-pop-chars {
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.stet-cjk-pop-charRow {
  line-height: 1.35;
}
.stet-cjk-pop-charHead {
  display: flex;
  align-items: baseline;
  gap: 6px;
}
.stet-cjk-pop-charGlyph {
  font-family: "Songti SC", "Noto Serif SC", "PingFang SC", Georgia, serif;
  font-size: 23px;
  font-weight: 500;
  line-height: 1.2;
}
.stet-cjk-pop-charDef {
  font-size: 11.5px;
  color: var(--dsw-alias-label-secondary, rgb(196, 190, 178));
}
.stet-cjk-pop-foot {
  margin-top: 7px;
  padding-top: 6px;
  border-top: 1px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.08));
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}
`;function x(e=globalThis.document){if(!e||!e.head)return null;let t=e.getElementById(y);return t||(t=e.createElement(`style`),t.id=y,t.textContent=b,e.head.appendChild(t)),t}var S=8,C=6,w=220;function T(e,t){return e===`personal`?`personal (pinned)`:e===`classical-override`?`classical (curated)`:e===`CC-CEDICT`?`CC-CEDICT`:e===`llm`?t?`AI · ${t}`:`AI (cached)`:``}function E({doc:e=null,win:t=null,client:n=null}={}){let r=()=>e||(typeof document<`u`?document:null),i=()=>t||(typeof window<`u`?window:null),a=()=>n||v(),o=null,s=null,c=null,l=null,u=null;function f(){l!==null&&(clearTimeout(l),l=null)}function p(){if(o?.anchor)try{o.anchor.classList?.remove(`stet-cjk-word--selected`,`stet-cjk-cm-word--selected`)}catch{}}function m(){if(f(),p(),u&&=(u(),null),c){try{c.disconnect()}catch{}c=null}s&&s.parentNode&&s.parentNode.removeChild(s),s=null,o=null}function h(){o&&o.mode===`hover`&&(f(),l=setTimeout(()=>{l=null,o&&o.mode===`hover`&&m()},w))}function g(){if(!o||!s||!o.anchor)return;let e=r();if(!e)return;if(o.anchor.isConnected===!1){m();return}let t=o.anchor.getBoundingClientRect(),n=s.offsetWidth||220,a=s.offsetHeight||96,c=e.documentElement?.clientWidth||i()?.innerWidth||1024,l=t.top-C>=a+S?`above`:`below`,u=t.left+t.width/2,d=Math.max(8,c-n-8),f=Math.max(8,Math.min(u-n/2,d)),p=Math.max(14,Math.min(u-f,n-14)),h=l===`above`?t.top-a-S:t.bottom+S;s.dataset.placement=l,s.style.top=`${Math.round(h)}px`,s.style.left=`${Math.round(f)}px`,s.style.setProperty(`--stet-cjk-arrow-x`,`${Math.round(p)}px`)}function _(){let e=r();if(!e||!s||!o)return;let t=a(),n=t.getPrefs(),{span:i}=o,c=Array.from(i.word||``),l=c.length>1,u=Array.isArray(i.charPinyin)?i.charPinyin:[];if(s.innerHTML=``,s.setAttribute(`aria-label`,`Gloss for ${i.word}`),l||i.gloss||o.loadingFallback||o.fallbackNote){let n=e.createElement(`div`);n.className=`stet-cjk-pop-word`;let r=e.createElement(`div`);r.className=`stet-cjk-pop-head`;let a=e.createElement(`span`);if(a.className=`stet-cjk-pop-hanzi`,a.textContent=i.word,r.appendChild(a),i.pinyin){let t=e.createElement(`span`);t.className=`stet-cjk-pop-py`,String(i.pinyin).trim().split(/\s+/).filter(Boolean).forEach((n,r)=>{r>0&&t.appendChild(e.createTextNode(` `));let i=d(n),a=e.createElement(`span`);i&&i>=1&&i<=4&&(a.className=`stet-cjk-tone-${i}`),a.textContent=n,t.appendChild(a)}),r.appendChild(t)}n.appendChild(r);let c=e.createElement(`div`);o.loadingFallback?(c.className=`stet-cjk-pop-muted`,c.textContent=`Looking up gloss via compile model…`):i.gloss?(c.className=`stet-cjk-pop-gloss`,c.textContent=i.gloss):o.fallbackNote?(c.className=`stet-cjk-pop-muted`,c.textContent=o.fallbackNote):l&&(c.className=`stet-cjk-pop-muted`,c.textContent=`No offline phrase gloss`),c.textContent&&n.appendChild(c);let u=e.createElement(`div`);u.className=`stet-cjk-pop-provRow`;let f=T(i.source,i.model),p=e.createElement(`span`);p.className=`stet-cjk-pop-prov`+(i.source===`llm`?` stet-cjk-pop-prov--llm`:``),p.textContent=f,u.appendChild(p);let m=e.createElement(`div`);if(m.className=`stet-cjk-pop-actions`,!i.gloss&&!o.loadingFallback){let t=e.createElement(`button`);t.type=`button`,t.className=`stet-cjk-pop-btn`,t.textContent=`Ask AI`,t.dataset.stetCjkAction=`ask-ai`,t.addEventListener(`click`,e=>{e.stopPropagation(),o&&(o.mode=`click`),y(!1)}),m.appendChild(t)}if(i.source===`llm`&&i.gloss&&!o.loadingFallback){let n=e.createElement(`button`);n.type=`button`,n.className=`stet-cjk-pop-btn`,n.textContent=`Pin`,n.title=`Promote this gloss into personal offline overrides`,n.dataset.stetCjkAction=`pin`,n.addEventListener(`click`,async e=>{e.stopPropagation(),o&&(await t.pinOverride({word:o.span.word,pinyin:o.span.pinyin||``,gloss:o.span.gloss})).ok&&o&&(o.span={...o.span,source:`personal`,model:null},_(),g())}),m.appendChild(n);let r=e.createElement(`button`);r.type=`button`,r.className=`stet-cjk-pop-btn`,r.textContent=`Retry`,r.dataset.stetCjkAction=`retry`,r.addEventListener(`click`,e=>{e.stopPropagation(),y(!0)}),m.appendChild(r);let i=e.createElement(`button`);i.type=`button`,i.className=`stet-cjk-pop-btn`,i.textContent=`Clear`,i.title=`Remove cached AI gloss`,i.dataset.stetCjkAction=`clear`,i.addEventListener(`click`,async e=>{e.stopPropagation(),o&&(await t.clearFallback(o.span.word,`llm`),o&&(o.span={...o.span,gloss:null,source:`char`,model:null},o.fallbackNote=`Cleared cached AI gloss`,_(),g()))}),m.appendChild(i)}(f||m.childNodes.length>0)&&(u.appendChild(m),n.appendChild(u)),s.appendChild(n)}let f=e.createElement(`div`);f.className=`stet-cjk-pop-chars`,c.forEach((n,r)=>{let i=o.chars?.[n]||t.getCharInfo(n)||{pinyin:[],english:[]},a=u[r]||i.pinyin?.[0]||``,s=d(a),c=e.createElement(`div`);c.className=`stet-cjk-pop-charRow`;let l=e.createElement(`div`);l.className=`stet-cjk-pop-charHead`;let p=e.createElement(`span`);if(p.className=`stet-cjk-pop-charGlyph`,p.textContent=n,l.appendChild(p),a){let t=e.createElement(`span`);t.className=`stet-cjk-pop-py`+(s&&s>=1&&s<=4?` stet-cjk-tone-${s}`:``),t.textContent=a,l.appendChild(t)}c.appendChild(l);let m=e.createElement(`div`);Array.isArray(i.english)&&i.english.length>0?(m.className=`stet-cjk-pop-charDef`,m.textContent=i.english.join(`; `)):(m.className=`stet-cjk-pop-muted`,m.textContent=`no definition`),c.appendChild(m),f.appendChild(c)}),s.appendChild(f);let p=e.createElement(`div`);p.className=`stet-cjk-pop-foot`;let h=e.createElement(`div`);h.className=`stet-cjk-pop-actions`;let v=e.createElement(`button`);v.type=`button`,v.className=`stet-cjk-pop-btn`,v.textContent=`Pinyin`,v.setAttribute(`aria-pressed`,n.pinyin?`true`:`false`),v.addEventListener(`click`,e=>{e.stopPropagation(),t.setPrefs({pinyin:!t.getPrefs().pinyin}),_(),g()}),h.appendChild(v);let b=e.createElement(`button`);b.type=`button`,b.className=`stet-cjk-pop-btn`,b.textContent=`Tones`,b.setAttribute(`aria-pressed`,n.tones?`true`:`false`),b.addEventListener(`click`,e=>{e.stopPropagation(),t.setPrefs({tones:!t.getPrefs().tones}),_(),g()}),h.appendChild(b),p.appendChild(h);let x=e.createElement(`button`);x.type=`button`,x.className=`stet-cjk-pop-btn`,x.textContent=`×`,x.setAttribute(`aria-label`,`Close gloss`),x.addEventListener(`click`,e=>{e.stopPropagation(),m()}),p.appendChild(x),s.appendChild(p)}async function y(e){if(!o)return;let t=o.span.word,n=o.context||``;o.loadingFallback=!0,o.fallbackNote=null,_(),g();let r=await a().requestFallbackGloss(t,{context:n,force:e});o&&o.span.word===t&&(o.loadingFallback=!1,r&&r.available?(o.span={...o.span,pinyin:r.pinyin||o.span.pinyin,gloss:r.gloss,source:r.source||`llm`,model:r.model||null},o.fallbackNote=null):r?.reason===`no_compile_model`||r?.reason===`fallback_unconfigured`?o.fallbackNote=`Configure compile model in Credo & Wire for AI fallback`:o.fallbackNote=r?.message||`AI gloss unavailable`,_(),g())}function b({anchor:e,span:t,chars:n=null,context:l=``,mode:d=`click`}){let p=r(),v=i();if(!p||!p.body||!e||!t?.word)return;if(f(),o?.anchor===e&&o?.span?.word===t.word){if(d===`click`&&o.mode===`click`){m();return}o.mode=d;return}m(),x(p);let b=a();o={anchor:e,span:{...t},chars:n||b.getCharsSnapshot(t.word),context:l,mode:d,loadingFallback:!1,fallbackNote:null};try{let t=e.classList?.contains(`stet-cjk-cm-word`)?`stet-cjk-cm-word--selected`:`stet-cjk-word--selected`;e.classList?.add(t)}catch{}s=p.createElement(`div`),s.className=`stet-cjk-popover`,s.dataset.stetCjkPopover=``,s.setAttribute(`role`,`note`),s.setAttribute(`aria-live`,`polite`),s.addEventListener(`mouseenter`,()=>{f()}),s.addEventListener(`mouseleave`,()=>{h()}),s.addEventListener(`mousedown`,()=>{o&&(o.mode=`click`)}),p.body.appendChild(s),_(),g();let S=e=>{e.key===`Escape`&&m()},C=e=>{let t=e.target;!t||typeof t.closest!=`function`?m():t.closest(`[data-stet-cjk-popover]`)||t.closest(`.stet-cjk-word`)||m()},w=()=>g();p.addEventListener(`keydown`,S),p.addEventListener(`pointerdown`,C,!0),p.addEventListener(`scroll`,w,!0),v?.addEventListener?.(`resize`,w),typeof ResizeObserver==`function`&&(c=new ResizeObserver(()=>g()),c.observe(s)),u=()=>{p.removeEventListener(`keydown`,S),p.removeEventListener(`pointerdown`,C,!0),p.removeEventListener(`scroll`,w,!0),v?.removeEventListener?.(`resize`,w)};let T=Array.from(t.word),E=T.length===1&&!(o.chars?.[T[0]]?.english?.length>0),D=!t.gloss&&(T.length>1||E);d===`click`&&D&&b.getPrefs().llmFallback&&y(!1)}return{open:b,close:m,scheduleHoverClose:h,cancelHoverClose:f,isOpen:()=>!!o,getState:()=>o}}var D=null;function O(e){return D||=E(e),D}var k=280;function A(e){let t=[0],n=0;for(let r of e)n+=r.length,t.push(n);return t}function j({StateEffect:e,Decoration:t,ViewPlugin:n,client:r=null,popover:i=null,hoverDelayMs:a=k}={}){if(!e||!t||!n)throw TypeError(`createCjkCm6ExtensionWith requires { StateEffect, Decoration, ViewPlugin }`);let o=r||v(),c=i||O({client:o}),l=e.define();return[n.fromClass(class{constructor(e){this.view=e,this.destroyed=!1,this.pendingLines=new Set,this.spanLookup=new Map,this.hoverTimer=null,this.decorations=t.none,x(e.dom.ownerDocument),this.unsubLexicon=o.subscribeLexicon(()=>{this.destroyed||this.view.dispatch({effects:l.of(null)})}),this.decorations=this.buildDecorations(e)}update(e){let t=e.transactions.some(e=>e.effects.some(e=>e.is(l)));(e.docChanged||e.viewportChanged||t)&&(e.view.composing||(this.decorations=this.buildDecorations(e.view)))}buildDecorations(e){this.spanLookup.clear();let n=[],r=new Set;for(let{from:i,to:a}of e.visibleRanges){let c=i;for(;c<=a;){let i=e.state.doc.lineAt(c);if(!r.has(i.number)){r.add(i.number);let e=i.text;if(s(e)){n.push(t.line({class:`stet-cjk-cm-line`}).range(i.from));let r=o.getCached(e);if(r&&Array.isArray(r.spans)&&r.spans.length>0){let a=A(e),o=Array.isArray(r.pinyinPerChar)?r.pinyinPerChar:[];for(let s of r.spans){let r=i.from+(a[s.start]??0),c=i.from+(a[s.end]??0);if(c<=r||c>i.to)continue;let l=`${r}:${c}`;this.spanLookup.set(l,{span:s,context:e}),n.push(t.mark({class:`stet-cjk-cm-word`,attributes:{"data-stet-cjk-cm-key":l,"data-cjk-word":s.word}}).range(r,c));for(let e=s.start;e<s.end;e+=1){let r=i.from+(a[e]??0),c=i.from+(a[e+1]??0);if(c<=r||c>i.to)continue;let l=o[e]||s.charPinyin?.[e-s.start]||``,u=d(l),f={};l&&(f[`data-py`]=l),u&&u>=1&&u<=4&&(f[`data-tone`]=String(u)),n.push(t.mark({class:`stet-cjk-cm-char`,attributes:f}).range(r,c))}}}else this.pendingLines.has(e)||(this.pendingLines.add(e),o.requestAnnotation(e).then(t=>{if(this.pendingLines.delete(e),!this.destroyed&&t)try{this.view.dispatch({effects:l.of(null)})}catch{}}))}}if(i.to>=a)break;c=i.to+1}}return t.set(n,!0)}lookupWordEl(e){if(!e||typeof e.closest!=`function`)return null;let t=e.closest(`[data-stet-cjk-cm-key]`);if(!t)return null;let n=t.getAttribute(`data-stet-cjk-cm-key`),r=n?this.spanLookup.get(n):null;return r?{wordEl:t,...r}:null}clearHover(){this.hoverTimer!==null&&(clearTimeout(this.hoverTimer),this.hoverTimer=null)}destroy(){this.destroyed=!0,this.clearHover(),typeof this.unsubLexicon==`function`&&this.unsubLexicon()}},{decorations:e=>e.decorations,eventHandlers:{mouseover(e){if(!o.getPrefs().enabled)return;let t=this.lookupWordEl(e.target);if(!t)return;this.clearHover(),c.cancelHoverClose();let{wordEl:n,span:r,context:i}=t;this.hoverTimer=setTimeout(()=>{this.hoverTimer=null,!this.destroyed&&n.isConnected&&c.open({anchor:n,span:r,chars:o.getCharsSnapshot(r.word),context:i,mode:`hover`})},a)},mouseout(e){let t=this.lookupWordEl(e.target);if(!t)return;let n=e.relatedTarget;n&&t.wordEl.contains?.(n)||(this.clearHover(),c.scheduleHoverClose())},mousedown(e){if(this.clearHover(),!e.altKey||!o.getPrefs().enabled)return;let t=this.lookupWordEl(e.target);t&&(e.preventDefault(),e.stopPropagation(),c.open({anchor:t.wordEl,span:t.span,chars:o.getCharsSnapshot(t.span.word),context:t.context,mode:`click`}))},keydown(){this.clearHover(),c.isOpen()&&c.getState()?.mode===`hover`&&c.close()},compositionend(){this.destroyed||this.view.dispatch({effects:l.of(null)})}}})]}var M=`input,textarea,select,option,script,style,noscript,code,pre,kbd,samp,svg,math,ruby,rt,rp,title,[contenteditable=""],[contenteditable="true"],[contenteditable="plaintext-only"],.cm-editor,[data-stet-cjk-managed],[data-stet-cjk-mirror],[data-stet-cjk-popover],[data-cjk-skip]`,N=350;function P(e){return!!(!e||e.nodeType!==1||typeof e.closest==`function`&&e.closest(M))}function F(e,t,n,r){let i=e.createDocumentFragment(),a=Array.from(t),o=Array.isArray(n?.spans)?n.spans:[],s=new Map(o.map(e=>[e.start,e])),l=Array.isArray(n?.pinyinPerChar)?n.pinyinPerChar:[],u=``,f=0,p=()=>{u&&=(i.appendChild(e.createTextNode(u)),``)};for(;f<a.length;){let n=a[f];if(!c(n)){u+=n,f+=1;continue}p();let o=s.get(f);if(o&&o.end>o.start&&o.end<=a.length){let n=e.createElement(`span`);n.className=`stet-cjk-word`,n.setAttribute(`role`,`button`),n.setAttribute(`tabindex`,`0`),n.dataset.stetCjkDom=`1`,n.dataset.cjkWord=o.word,o.pinyin&&n.setAttribute(`aria-label`,`${o.word} (${o.pinyin})`),r.set(n,{span:o,context:t.slice(Math.max(0,o.start-20),Math.min(t.length,o.end+20))});for(let t=o.start;t<o.end;t+=1){let r=e.createElement(`ruby`);r.className=`stet-cjk-ruby`,r.appendChild(e.createTextNode(a[t]));let i=l[t]||o.charPinyin?.[t-o.start]||``;if(i){let t=e.createElement(`rt`),n=d(i);n&&n>=1&&n<=4&&(t.className=`stet-cjk-tone-${n}`),t.textContent=i,r.appendChild(t)}n.appendChild(r)}i.appendChild(n),f=o.end}else u+=n,f+=1}return p(),i}function I({root:e=null,doc:t=null,client:n=null,popover:r=null,settleMs:i=N}={}){let a=t||e?.ownerDocument||(typeof document<`u`?document:null),o=e||a?.body||null;if(!a||!o)return{dispose(){},scanNow(){}};x(a);let c=n||v({doc:a}),l=r||O({doc:a,client:c}),u=new WeakMap,d=new WeakMap,f=new Set,p=new WeakMap,m=new Map,h=!1,g=!1;function _(e,t=!1){let n=u.get(e);if(n&&(u.delete(e),n.parentNode)){g=!0;try{n.parentNode.removeChild(n)}finally{g=!1}}if(t){let t=d.get(e);if(typeof t==`string`&&e.data===``){g=!0;try{e.data=t}finally{g=!1}}}for(let t of f)if(t.textNode===e){f.delete(t);break}}async function y(e){if(h||!e||!e.isConnected)return;let t=e.parentElement;if(!t||P(t))return;let n=e.data;if(!s(n))return;let r=await c.requestAnnotation(n);if(h||!r||!Array.isArray(r.spans)||r.spans.length===0||!e.isConnected||e.parentElement!==t||e.data!==n)return;_(e,!1);let i=a.createElement(`span`);i.dataset.stetCjkMirror=`1`,i.appendChild(F(a,n,r,p)),g=!0;try{d.set(e,n),e.data=``,t.insertBefore(i,e.nextSibling),u.set(e,i),f.add({textNode:e,mirror:i})}finally{g=!1}}function b(e){if(h||!e||!e.isConnected||e.nodeType===1&&P(e)||typeof a.createTreeWalker!=`function`)return;let t=a.createTreeWalker(e,4,{acceptNode(e){return!e.data||!s(e.data)||P(e.parentElement)?2:1}}),n=[],r=t.nextNode();for(;r;)n.push(r),r=t.nextNode();for(let e of n)y(e)}function S(e){if(h||!e||e.nodeType!==1||P(e))return;let t=m.get(e);t!==void 0&&clearTimeout(t);let n=setTimeout(()=>{m.delete(e),b(e)},i);m.set(e,n)}function C(e){if(e){if(e.nodeType===3)_(e,!1);else if(e.nodeType===1&&e.childNodes?.length)for(let t of e.childNodes)C(t)}}let w=null;typeof MutationObserver==`function`&&(w=new MutationObserver(e=>{if(!(h||g)){for(let t of e)if(t.type===`characterData`){let e=t.target;e&&e.nodeType===3&&(u.has(e)&&e.data!==``&&_(e,!1),s(e.data)&&e.parentElement&&S(e.parentElement))}else if(t.type===`childList`){for(let e of t.removedNodes||[])C(e);for(let e of t.addedNodes||[])e.nodeType===3&&s(e.data)&&e.parentElement?S(e.parentElement):e.nodeType===1&&!P(e)&&S(e)}}}),w.observe(o,{childList:!0,characterData:!0,subtree:!0}));let T=(e,t)=>{let n=p.get(e);n&&c.getPrefs().enabled&&(t.stopPropagation(),l.open({anchor:e,span:n.span,chars:c.getCharsSnapshot(n.span.word),context:n.context,mode:`click`}))},E=e=>{let t=e.target;if(!t||typeof t.closest!=`function`)return;let n=t.closest(`.stet-cjk-word[data-stet-cjk-dom="1"]`);n&&T(n,e)},D=e=>{if(e.key!==`Enter`&&e.key!==` `)return;let t=e.target;if(!t||typeof t.closest!=`function`)return;let n=t.closest(`.stet-cjk-word[data-stet-cjk-dom="1"]`);n&&(e.preventDefault(),T(n,e))};o.addEventListener(`click`,E),o.addEventListener(`keydown`,D);let k=c.subscribeLexicon(e=>{if(!h&&e)for(let t of Array.from(f)){let n=d.get(t.textNode);t.textNode.isConnected?typeof n==`string`&&n.includes(e)&&(_(t.textNode,!0),y(t.textNode)):_(t.textNode,!1)}});return b(o),{scanNow:()=>b(o),dispose(){h=!0,w&&=(w.disconnect(),null);for(let e of m.values())clearTimeout(e);m.clear(),o.removeEventListener(`click`,E),o.removeEventListener(`keydown`,D),k();for(let e of Array.from(f))_(e.textNode,!0)}}}var L=new WeakMap;function R(e,{client:t=null,popover:n=null}={}){let r=e.createElement,{useEffect:i,useState:a}=e;return function({text:e,context:o=``,className:l=``}){let u=typeof e==`string`?e:String(e??``),f=t||v(),p=n||O({client:f}),[m,h]=a(()=>s(u)?f.getCached(u):null),[g,_]=a(0);if(i(()=>{x()},[]),i(()=>{if(!s(u)){h(null);return}let e=!1,t=f.getCached(u);if(t)h(t);else return f.requestAnnotation(u).then(t=>{!e&&t&&h(t)}),()=>{e=!0}},[u,g,f]),i(()=>{if(s(u))return f.subscribeLexicon(e=>{e&&u.includes(e)&&_(e=>e+1)})},[u,f]),!s(u))return l?r(`span`,{className:l},u):u;if(!m||!Array.isArray(m.spans)||m.spans.length===0)return r(`span`,{className:l||void 0,"data-stet-cjk-managed":``},u);let y=Array.from(u),b=new Map(m.spans.map(e=>[e.start,e])),S=Array.isArray(m.pinyinPerChar)?m.pinyinPerChar:[],C=[],w=``,T=0,E=e=>{w&&=(C.push(r(`span`,{key:`t-${e}`},w)),``)};for(;T<y.length;){let e=y[T];if(!c(e)){w+=e,T+=1;continue}E(T);let t=b.get(T);if(t&&t.end>t.start&&t.end<=y.length){let e=y.slice(t.start,t.end),n=o||u.slice(Math.max(0,t.start-20),Math.min(u.length,t.end+20));C.push(r(`span`,{key:`w-${t.start}`,className:`stet-cjk-word`,role:`button`,tabIndex:0,"data-cjk-word":t.word,"aria-label":t.pinyin?`${t.word} (${t.pinyin})`:t.word,onClick:e=>{e.stopPropagation(),p.open({anchor:e.currentTarget,span:t,chars:f.getCharsSnapshot(t.word),context:n,mode:`click`})},onKeyDown:e=>{(e.key===`Enter`||e.key===` `)&&(e.preventDefault(),e.stopPropagation(),p.open({anchor:e.currentTarget,span:t,chars:f.getCharsSnapshot(t.word),context:n,mode:`click`}))}},e.map((e,n)=>{let i=S[t.start+n]||t.charPinyin?.[n]||``,a=d(i),o=a&&a>=1&&a<=4?`stet-cjk-tone-${a}`:void 0;return r(`ruby`,{key:`c-${t.start+n}`,className:`stet-cjk-ruby`},e,i?r(`rt`,{className:o},i):null)}))),T=t.end}else w+=e,T+=1}return E(T),r(`span`,{className:l||void 0,"data-stet-cjk-managed":``},C)}}function z(e,t,n=null){if(typeof t!=`string`||!s(t))return t;let r=L.get(e);return r||(r=R(e),L.set(e,r)),e.createElement(r,{text:t,context:n?.context||``,className:n?.className||``})}function B(){return{apply(e){let t=Object.freeze({version:1,renderCjk:z,createCjkTextComponent:R,createCm6Extension:j,buildRuneToUtf16Offsets:A,getSharedCjkClient:v,getSharedCjkPopover:O,ensureCjkStyles:x,hasCjk:s,isCjkRune:c,toneOf:d}),n=typeof window<`u`?window.__STET_CJK_BRIDGE__:void 0;if(typeof window<`u`){window.__STET_CJK_BRIDGE__=t;try{window.dispatchEvent(new CustomEvent(`stet:cjk-bridge-changed`,{detail:{bridge:t}}))}catch{}}let r=null;typeof document<`u`&&document.body&&(r=I({root:document.body}));let i=()=>{if(r&&=(r.dispose(),null),typeof window<`u`&&window.__STET_CJK_BRIDGE__===t){n===void 0?delete window.__STET_CJK_BRIDGE__:window.__STET_CJK_BRIDGE__=n;try{window.dispatchEvent(new CustomEvent(`stet:cjk-bridge-changed`,{detail:{bridge:null}}))}catch{}}};return typeof e?.effect==`function`&&e.effect(()=>i,`stet-cjk: dom observer & bridge`),i}}}return typeof window<`u`&&window.__ModuleLoader__&&typeof window.__ModuleLoader__.load==`function`&&window.__ModuleLoader__.load({id:`@stet/dsh-cjk`,factory(){return B()}}),e.createCjkBrowserPlugin=B,e})({});