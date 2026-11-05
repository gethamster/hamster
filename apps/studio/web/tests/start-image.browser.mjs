import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({root:fileURLToPath(new URL('..',import.meta.url)),server:{host:'127.0.0.1',port:0}});
await server.listen();
const browser = await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const page = await browser.newPage({viewport:{width:900,height:1000}});
page.setDefaultTimeout(10000);
const errors=[];
page.on('pageerror',error=>errors.push(error.message));
const shot=async(name)=>{if(process.env.START_IMAGE_SHOTS){await page.waitForTimeout(300);await page.screenshot({path:`${process.env.START_IMAGE_SHOTS}/${name}.png`,fullPage:true});}};
try{
  await page.goto(`${server.resolvedUrls.local[0]}tests/start-image.html`);
  const lines=page.locator('.start-image-line');
  await lines.first().waitFor();
  assert.deepEqual(await lines.allInnerTexts(),[
    'Started from the Atlas snapshot (built from acme/atlas @ 995be55)',
    'Started on the plain thread image: the snapshot is being rebuilt for the new thread image',
    'Started on the plain thread image: Atlas has no sandbox snapshot yet',
    "Started on the plain thread image: the recorded snapshot was refused (its image is outside this project's snapshot repository)",
    'Started from the operator-configured snapshot',
    'Moved to the Docker runtime: started from the Atlas snapshot (built from acme/atlas @ 995be55)',
  ]);
  // Each line sits at its time between the messages, and names its exact image on hover.
  const order=await page.locator('.messages article, .messages .start-image-line').evaluateAll(nodes=>nodes.map(n=>n.matches('article')?'message':'line'));
  assert.deepEqual(order,['message','line','message','line','line','line','line','message','line','message']);
  assert.match(await lines.first().getAttribute('title'),/@sha256:1{64}$/);
  // Text, not colour, carries the meaning: the line uses the secondary text token in both themes.
  const color=()=>lines.first().evaluate(el=>getComputedStyle(el).color);
  const light=await color();
  await shot('start-image-light');
  await page.evaluate(()=>document.documentElement.classList.add('dark'));
  assert.notEqual(await color(),light);
  await shot('start-image-dark');
  await page.setViewportSize({width:390,height:900});
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=document.documentElement.clientWidth),true);
  await shot('start-image-dark-narrow');
  assert.deepEqual(errors,[]);
  console.log('start image lines: ok');
}finally{
  await browser.close();
  await server.close();
}
