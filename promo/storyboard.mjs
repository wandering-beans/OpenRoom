// Run from the project root with node promo/storyboard.mjs. Captures stay in dist.
import {readFileSync, writeFileSync} from 'node:fs'
import {execFileSync} from 'node:child_process'
import assert from 'node:assert/strict'

const out = 'dist/openroom-pv'
const shots = readFileSync('promo/OpenRoom-PV-03.md','utf8').split('\n')
  .filter(line=>/^\| \d+–/.test(line)).map(line=>{
    const [time,notes,voice,subtitle]=line.split('|').slice(1,5).map(s=>s.trim())
    return [...time.split('–'),notes,voice,subtitle]
  })
const keyframes = [
  ['OpenRoom',2.21],['Library / Develop / Export',7.95],['Library',11.46],
  ['Linked Zoom',16.94],['RAW Development',21.25],['Masking',28.7],
  ['7 Film Looks',32.7],['Grain',38.8],['Before / After',43],
  ['Sync Settings',47],['Export',51.7],['OpenRoom',58]
]
assert.equal(shots.length,keyframes.length)
let end = 0
for(const [start,stop] of shots){
  assert(+start===end && +stop>+start)
  end=+stop
}
assert.equal(end,60)
const clock = n => [Math.floor(n/60),n%60].map(v=>String(v).padStart(2,'0')).join(':')
const escape = s => s.replaceAll('&','&amp;').replaceAll('<','&lt;').replaceAll('>','&gt;')
function panel(row,i,small){
  const [start,stop,notes,voice,sub]=row.map(escape)
  const [title,at]=keyframes[i]
  assert(+start<=at && at<+stop)
  const width=small?640:1920
  const data=execFileSync('ffmpeg',['-v','error','-ss',String(at),'-i',out+'/OpenRoom-PV.mp4','-vf','scale='+width+':-2:flags=lanczos','-frames:v','1','-c:v','libwebp','-quality',small?'85':'94','-f','webp','-'],{maxBuffer:8e6}).toString('base64')
  return `<article><div class="meta"><b>${String(i+1).padStart(2,'0')}</b><strong>${title}</strong><time>${clock(start)} – ${clock(stop)}</time></div>
    <button class="frame" aria-label="${title}を拡大"><img alt="${title}" src="data:image/webp;base64,${data}"></button>
    <p lang="en">${voice||'Music only'}</p><p>${sub}</p><p class="notes">${notes}</p></article>`
}
const layout = `<!doctype html><html lang="ja"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>OpenRoom • Introducing OpenRoom</title>
<style>
*{box-sizing:border-box}body{margin:0;line-height:1.5;font-family:var(--font-sans,system-ui)}
main{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:22px 16px}
.meta,footer,nav{display:flex;align-items:center;gap:10px} .meta{font-size:13px;margin-bottom:7px}
time,b,footer,nav{font:500 11px var(--font-mono,monospace);letter-spacing:.03em}
time{margin-left:auto;color:var(--muted-foreground,#999)}b{color:var(--foreground);border-bottom:2px solid #d9955e}
button{cursor:pointer;color:inherit;border:0;padding:0;font:inherit;background:none}
.frame{display:grid;place-items:center;width:100%;position:relative;overflow:hidden;aspect-ratio:16/9;background:#000;container-type:inline-size;cursor:zoom-in;border-radius:3px}
img{width:100%;display:block;position:absolute}
p{font-size:13px;margin:7px 0 0}.notes,footer{color:var(--muted-foreground,#98989e);font-size:12px;line-height:1.65;margin-top:4px}
footer{flex-wrap:wrap;margin-top:22px;border-top:1px solid var(--border,#555);padding-top:12px}a{color:inherit}
dialog{background:var(--background,#151515);color:var(--foreground,#eee);width:min(95vw,1080px);border:1px solid var(--border,#444);padding:16px;border-radius:10px}
dialog::backdrop{background:#000c}dialog .frame{cursor:zoom-out}nav{margin-top:12px}nav button{padding:8px 12px;border:1px solid var(--border,#565656);border-radius:6px}nav button:last-child{margin-left:auto}
@media(max-width:560px){main{grid-template-columns:1fr}}
@media print{article{break-inside:avoid}dialog,nav{display:none}*{print-color-adjust:exact}}
</style>`
const interaction=`<dialog aria-label="カット詳細"><section></section><nav><button id="prev">← 前へ</button><button id="next">次へ →</button><button id="close">閉じる</button></nav></dialog>
<script>
const frames=[...document.querySelectorAll('main article')],dialog=document.querySelector('dialog')
let current=0
function show(i){
 current=(i+frames.length)%frames.length
 const shot=frames[current].cloneNode(true)
 shot.querySelector('.frame').onclick=()=>dialog.close()
 shot.querySelector('.frame').setAttribute('aria-label','閉じる')
 dialog.querySelector('section').replaceChildren(shot)
 if(!dialog.open)dialog.showModal()
 dialog.querySelector("button").focus({preventScroll:true})
}
frames.forEach((shot,i)=>shot.querySelector('button').onclick=()=>show(i))
document.querySelector('#prev').onclick=()=>show(current-1)
document.querySelector('#next').onclick=()=>show(current+1)
document.querySelector('#close').onclick=()=>dialog.close()
dialog.onkeydown=e=>{if(e.key==='ArrowLeft')show(current-1);if(e.key==='ArrowRight')show(current+1)}
</script></html>`
for(const small of [false,true]){
 const intro=small?'<style>main .notes,footer{display:none}main{row-gap:18px}main p{font-size:12px}</style>':
 `<style>:root{color-scheme:dark;--background:#121314;--foreground:#f6f5f1;--muted-foreground:#babbbf}body{max-width:1280px;margin:auto;padding:4%;background:var(--background);color:var(--foreground)}header{margin-bottom:34px}h1{font-size:clamp(26px,4.5vw,56px);letter-spacing:-.05em;line-height:1.08;margin:16px 0}main{gap:32px 24px}p{font-size:16px}.notes{font-size:14px}header small{letter-spacing:.12em}</style>
 <header><small>OpenRoom　 /　 STORYBOARD　 03</small><h1>Introducing OpenRoom</h1>60秒　·　16:9　·　英語ナレーション／日本語字幕　·　画像を選択すると拡大</header>`
 const credits=`<footer>OpenRoom UI / Coast　 ·　 Pexels
 <a href="https://www.pexels.com/video/close-up-of-people-surfing-4927244/">Roman Odintsov</a>
 <a href="https://www.pexels.com/photo/dynamic-surfer-riding-impressive-ocean-wave-32276045/">Mateo Franciosi</a>
 <a href="https://www.pexels.com/photo/people-surfing-on-the-beach-4318913/">Jess Loiterton</a>
 <a href="https://www.pexels.com/photo/dynamic-barrel-wave-captured-on-hawaiian-coast-29275768/">Tommy Pierucki</a></footer>`
 writeFileSync(out+(small?'/inline.html':'/OpenRoom-storyboard.html'),layout+intro+'<main>'+shots.map((s,i)=>panel(s,i,small)).join('\n')+'</main>'+credits+interaction)
}
