import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { quickTargets, defaultSlots, preferences, assignSlot } from "./quickTargets.mjs";
const caps = JSON.parse(readFileSync(new URL("./fixtures/capabilities.json", import.meta.url)));
const png = { kind:"image", extension:"png", probe_status:"Recognized" };
const choose = (files, clip=false) => quickTargets(caps,files,clip,"More","Lossless");

test("wheel quick and child choices respect descriptor visibility", () => {
  const { actions, items } = choose([png]);
  assert.equal(items[1].id,"webp");
  assert.equal(actions.get("webp").options.webp_mode,"lossless");
  assert.equal(actions.get("webp").options.quality,undefined);
  assert.equal(actions.get("webp-80").options.webp_mode,"lossy");
  assert.equal(actions.get("webp-80").options.quality,80);
  assert.equal(actions.get("jpg-85").options.quality,85);
  assert.equal(actions.has("more"),false);
});

test("common targets only, no accidental mixed batch or invented PDF merge", () => {
  assert.equal(choose([png,{...png,kind:"audio"}]).items.length,0);
  assert.equal(choose([{...png,probe_status:"Failed"}]).items.length,0);
  const multi=choose([png,{...png,extension:"svg"}]);
  assert.equal(multi.items[3].disabled,true);
  assert.equal(multi.actions.has("pdf"),false);
  assert.equal(choose([png,png]).items[3].hint,"2 × PDF");
  const clip=choose([png],true);
  assert.deepEqual(clip.items.map(item=>item.id),multi.items.map(item=>item.id));
  assert.deepEqual(clip.items.filter(i=>!i.disabled).map(i=>i.id),["jpg","webp","png"]);
});

test("sound and video get their own wheel, and a mix of kinds gets none", () => {
  const wav = { kind:"audio", extension:"wav", probe_status:"Recognized" };
  const mov = { kind:"video", extension:"mov", probe_status:"Recognized" };
  const sound = choose([wav]);
  assert.deepEqual(sound.items.slice(0,5).map(i=>i.id), ["mp3","wav","flac","ogg","opus"]);
  assert.equal(sound.items[0].suggested, true);
  assert.ok(sound.items[0].children?.length, "MP3 offers bitrates");
  assert.equal(sound.actions.get(sound.items[0].children[0].id).options.bitrate_kbps, Number(sound.items[0].children[0].label));
  const film = choose([mov]);
  assert.deepEqual(film.items.slice(0,5).map(i=>i.id), ["mp4","webm","mkv","gif","mp3"]);
  assert.equal(film.actions.get("mp4").ffmpeg, true);
  assert.equal(film.items[0].suggested, true);
  assert.equal(choose([wav,mov]).items.length, 0);
  assert.equal(choose([wav],true).items.length, 0, "the clipboard holds pictures only");
});

test("one ordered PDF is an explicit secondary action, separate PDFs stay the default", () => {
  const group = files => quickTargets(caps,files,false,"More","Lossless",undefined,{combine:"One PDF",pdf:"Separate PDFs"});
  const { items, actions } = group([png,png]);
  assert.deepEqual(items[3].children.map(i=>i.id),["pdf-one","pdf"]);
  assert.equal(actions.get("pdf").target,"pdf");
  assert.equal(actions.has("pdf-one"),false);
  assert.equal(group([png]).items[3].children,undefined);
  assert.equal(group([png,{...png,extension:"svg"}]).items[3].children,undefined);
});

test("200ms default, invalid layouts recover, pinning a used format swaps directions", () => {
  assert.equal(preferences().delay,200);
  assert.equal(preferences({delay:0}).delay,-1, "0 meant hold before v2");
  assert.equal(preferences({v:2,delay:0}).delay,0);
  assert.equal(preferences().size,100);
  assert.equal(preferences({size:130}).size,130);
  assert.equal(preferences({size:500}).size,100, "unknown sizes fall back");
  assert.equal(preferences({v:2,delay:50}).delay,50);
  assert.equal(preferences({v:2,delay:-1}).delay,-1);
  assert.equal(preferences({v:2,delay:17}).delay,200);
  assert.equal(preferences({delay:300}).delay,300);
  assert.deepEqual(preferences({slots:Array(5).fill("jpg")}).slots,defaultSlots);
  assert.deepEqual(assignSlot(defaultSlots,0,"avif"),["avif","webp","jpg","pdf","png"]);
});

test("recommendations change without moving targets or adding a format to a route", () => {
  const photo=choose([{...png,extension:"heic"}]);
  const fixed=choose([png]);
  assert.deepEqual(photo.items.map(i=>i.id),fixed.items.map(i=>i.id));
  assert.equal(fixed.items.find(i=>i.suggested).id,"webp");
  assert.equal(photo.items.find(i=>i.suggested).id,"jpg");
  assert.equal(fixed.items[2].defaultLabel,"90%");
  assert.equal(fixed.items[1].defaultLabel,"Lossless");
  function check(group){
    assert.ok(group.length<=6);
    group.forEach(entry=>{
      if(entry.children)check(entry.children);
      if(entry.openOnClick)assert.equal(fixed.actions.has(entry.id),false);
    });
  }
  check(fixed.items);
});
