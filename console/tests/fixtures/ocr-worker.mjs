#!/usr/bin/env node
// JSONL PaddleOCR stand-in for gateway contracts. Actual PaddleOCR is tested separately.
import { existsSync } from 'node:fs';
import readline from 'node:readline';
const input = readline.createInterface({ input: process.stdin });
for await (const line of input) {
  const request = JSON.parse(line);
  const bytes = Buffer.from(request.imageBase64, 'base64');
  const width = bytes.readUInt32BE(16), height = bytes.readUInt32BE(20);
  const fault = process.env.FIXTURE_OCR_ERROR;
  if (fault === '1' || (fault === 'screen' && width === 390) || (fault === 'models' && !existsSync(process.env.OCR_MODEL_DIR))) {
    process.stdout.write(JSON.stringify({ id: request.id, error: 'OCR fixture unavailable' }) + '\n');
    continue;
  }
  if(process.env.FIXTURE_CALCULATOR && width===390){
    const text=process.env.FIXTURE_CALCULATOR;
    const row={text,confidence:0.98,polygon:[[120,35],[270,35],[270,95],[120,95]]};
    if(request.topRows!==undefined && (request.topRows!==165 || request.batches!==undefined))throw new Error('invalid display band');
    process.stdout.write(JSON.stringify({id:request.id,width,height:request.topRows??height,lines:[row],truncated:false})+'\n');
    continue;
  }
  const nav=process.env.FIXTURE_NAV_ROW;
  if(nav && width===390) {
    const y=nav==='misaligned'?300:100;
    const row={text:'关于手机',confidence:nav==='uncertain'?0.6:0.98,polygon:[[25,y],[115,y],[115,y+40],[25,y+40]]};
    process.stdout.write(JSON.stringify({id:request.id,width,height,lines:nav==='duplicates'?[row,row]:[row],truncated:nav==='truncated'})+'\n');
    continue;
  }
  process.stdout.write(JSON.stringify({ id: request.id, width, height, lines: [{
    text: 'Fixture screen', confidence: 0.99,
    polygon: [[0, 0], [width, 0], [width, height], [0, height]],
  }], truncated: false }) + '\n');
}
