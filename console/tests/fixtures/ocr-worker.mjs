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
  process.stdout.write(JSON.stringify({ id: request.id, width, height, lines: [{
    text: 'Fixture screen', confidence: 0.99,
    polygon: [[0, 0], [width, 0], [width, height], [0, height]],
  }], truncated: false }) + '\n');
}
