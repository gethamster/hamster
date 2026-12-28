// The Threads table draws only the rows near the view once a group holds more than 50 threads, so a check on a
// long list scrolls through it as a person does instead of counting the rows the page holds at one moment.
import assert from 'node:assert/strict';

/** Moves the list's own scroller to its `top`, to its `end` or one step `down`; true once it is at its end and nothing more came. */
const scroll=(page,to)=>page.locator('.thread-list table').evaluate(async(table,to)=>{
 let scroller=table;
 while(scroller&&!(/auto|scroll/.test(getComputedStyle(scroller).overflowY)&&scroller.scrollHeight>scroller.clientHeight))scroller=scroller.parentElement;
 scroller??=document.scrollingElement;
 const painted=()=>new Promise(done=>requestAnimationFrame(()=>requestAnimationFrame(done)));
 // Half a view at a time, so no row passes by between two reads.
 scroller.scrollTop=to==='top'?0:to==='end'?scroller.scrollHeight:scroller.scrollTop+scroller.clientHeight/2;
 await painted();await painted();
 return scroller.scrollTop+scroller.clientHeight>=scroller.scrollHeight-1;
},to);

/** Scrolls from the first thread to the last, and gives every listed title once, in the list's order.
 * `visit` runs at each step, for a check on the rows drawn there. */
export async function listedThreads(page,visit=async()=>{}){
 const titles=new Map();
 let atEnd=await scroll(page,'top');
 for(let step=0;;step++){
  assert.ok(step<400,'the list ends');
  const drawn=await page.locator('.thread-list tr.list-row').evaluateAll(rows=>rows.map(row=>[
   `${row.closest('tbody').getAttribute('aria-label')??''} ${row.dataset.virtualIndex}`,row.querySelector('.list-row-title').innerText.trim()]));
  for(const [place,title] of drawn){
   assert.equal(titles.get(place)??title,title,`place ${place} keeps its thread while the list scrolls`);
   titles.set(place,title);
  }
  await visit();
  if(atEnd)break;
  atEnd=await scroll(page,'down');
 }
 const listed=[...titles.values()];
 assert.equal(new Set(listed).size,listed.length,'no thread is listed twice');
 return listed;
}

/** Scrolls the list until it draws `row` (a locator): looks at its end and its top first, then walks down from there. */
export async function scrollToThread(page,row,message,timeout=20000){
 const deadline=Date.now()+timeout;
 for(let to='end';!await row.count();){
  assert.ok(Date.now()<deadline,`${message}: the list draws the thread`);
  const atEnd=await scroll(page,to);
  to=to==='end'||atEnd?'top':'down';
 }
}

/** Reads the whole list until it holds `count` threads: its later pages load while it scrolls. */
export async function waitForThreads(page,count,message,timeout=20000){
 const deadline=Date.now()+timeout;
 for(;;){
  const listed=await listedThreads(page);
  if(listed.length===count)return listed;
  assert.ok(listed.length<count&&Date.now()<deadline,`${message}: ${listed.length} of ${count} listed`);
  await page.waitForTimeout(100);
 }
}
