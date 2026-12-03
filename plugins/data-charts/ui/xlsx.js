(function (global) {
  'use strict';

  var DEFAULT_MAX_ROWS = 5000;
  var MAX_XLSX_ENTRIES = 512;
  var MAX_UNCOMPRESSED_ENTRY = 32 * 1024 * 1024;
  var MAX_UNCOMPRESSED_TOTAL = 64 * 1024 * 1024;

  function toUint8Array(input) {
    if (input instanceof Uint8Array) return input;
    if (input instanceof ArrayBuffer) return new Uint8Array(input);
    if (ArrayBuffer.isView(input)) return new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
    if (typeof input === 'string') return new TextEncoder().encode(input);
    throw new Error('不支持的文件缓冲区类型');
  }

  function decodeXmlEntities(str) {
    if (!str || str.indexOf('&') < 0) return str || '';
    return str.replace(/&(#x[0-9a-fA-F]+|#[0-9]+|lt|gt|amp|quot|apos|nbsp);/g, function (_m, entity) {
      if (entity[0] === '#') {
        var code = entity[1] === 'x' || entity[1] === 'X'
          ? parseInt(entity.slice(2), 16)
          : parseInt(entity.slice(1), 10);
        return Number.isFinite(code) ? String.fromCodePoint(code) : '';
      }
      if (entity === 'lt') return '<';
      if (entity === 'gt') return '>';
      if (entity === 'amp') return '&';
      if (entity === 'quot') return '"';
      if (entity === 'apos') return "'";
      if (entity === 'nbsp') return ' ';
      return '';
    });
  }

  function parseXmlAttrs(attrStr) {
    var attrs = Object.create(null);
    if (!attrStr) return attrs;
    var re = /([A-Za-z0-9_:-]+)\s*=\s*(?:"([^"]*)"|'([^']*)')/g;
    var m;
    while ((m = re.exec(attrStr)) !== null) {
      attrs[m[1]] = decodeXmlEntities(m[2] !== undefined ? m[2] : (m[3] || ''));
    }
    return attrs;
  }

  function decodeTextBuffer(bytes) {
    if (bytes.length >= 2 && bytes[0] === 0xFF && bytes[1] === 0xFE) {
      return new TextDecoder('utf-16le').decode(bytes.subarray(2));
    }
    if (bytes.length >= 2 && bytes[0] === 0xFE && bytes[1] === 0xFF) {
      var swapped = new Uint8Array(bytes.length - 2);
      for (var i = 2; i + 1 < bytes.length; i += 2) {
        swapped[i - 2] = bytes[i + 1];
        swapped[i - 1] = bytes[i];
      }
      return new TextDecoder('utf-16le').decode(swapped);
    }
    if (bytes.length >= 3 && bytes[0] === 0xEF && bytes[1] === 0xBB && bytes[2] === 0xBF) {
      return new TextDecoder('utf-8').decode(bytes.subarray(3));
    }
    return new TextDecoder('utf-8').decode(bytes);
  }

  function getChartsModel() {
    if (global.DataChartsModel) return global.DataChartsModel;
    if (global.CodyncDataCharts) return global.CodyncDataCharts;
    if (typeof require === 'function') {
      try {
        return require('./charts.js');
      } catch (_e) {}
    }
    return null;
  }

  function normalizeScalar(raw) {
    if (raw === null || raw === undefined) return '';
    if (typeof raw === 'number' || typeof raw === 'boolean') return raw;
    var s = String(raw);
    var trimmed = s.trim();
    if (!trimmed) return '';
    if (/^[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?$/.test(trimmed)) {
      var num = Number(trimmed);
      if (Number.isFinite(num)) return num;
    }
    return s;
  }

  function makeColumnNames(headerRow, maxCols) {
    var seen = Object.create(null);
    var cols = [];
    var count = Math.max(maxCols || 0, headerRow ? headerRow.length : 0);
    for (var i = 0; i < count; i++) {
      var raw = headerRow && headerRow[i] != null ? String(headerRow[i]).trim() : '';
      var base = raw || ('列' + (i + 1));
      var name = base;
      var suffix = 2;
      while (seen[name]) {
        name = base + '_' + suffix;
        suffix += 1;
      }
      seen[name] = true;
      cols.push(name);
    }
    return cols;
  }

  function gridToDataset(grid, maxRows) {
    var limit = Math.max(10, Math.min(50000, parseInt(maxRows, 10) || DEFAULT_MAX_ROWS));
    var nonEmpty = [];
    for (var i = 0; i < grid.length; i++) {
      var row = grid[i];
      if (!row || row.length === 0) continue;
      var hasVal = false;
      for (var c = 0; c < row.length; c++) {
        if (row[c] !== null && row[c] !== undefined && String(row[c]).trim() !== '') {
          hasVal = true;
          break;
        }
      }
      if (hasVal) nonEmpty.push(row);
    }
    if (nonEmpty.length === 0) {
      return { columns: [], rows: [], totalRows: 0, truncated: false };
    }
    var header = nonEmpty[0];
    var dataRowsRaw = nonEmpty.slice(1);
    var totalRows = dataRowsRaw.length;
    var truncated = totalRows > limit;
    var sliced = truncated ? dataRowsRaw.slice(0, limit) : dataRowsRaw;
    var maxCols = header.length;
    for (var r = 0; r < sliced.length; r++) {
      if (sliced[r].length > maxCols) maxCols = sliced[r].length;
    }
    var columns = makeColumnNames(header, maxCols);
    var rows = sliced.map(function (arr) {
      var obj = {};
      for (var c = 0; c < columns.length; c++) {
        obj[columns[c]] = c < arr.length ? normalizeScalar(arr[c]) : '';
      }
      return obj;
    });
    return { columns: columns, rows: rows, totalRows: totalRows, truncated: truncated };
  }

  async function inflateRaw(bytes, maxBytes) {
    var limit = Number.isFinite(maxBytes) && maxBytes > 0
      ? Math.min(MAX_UNCOMPRESSED_ENTRY, maxBytes)
      : MAX_UNCOMPRESSED_ENTRY;
    if (typeof DecompressionStream === 'function') {
      var ds = new DecompressionStream('deflate-raw');
      var writer = ds.writable.getWriter();
      var reader = ds.readable.getReader();
      var chunks = [];
      var total = 0;
      var aborted = false;

      var writePromise = (async function () {
        try {
          var CHUNK_SIZE = 65536;
          for (var off = 0; off < bytes.length && !aborted; off += CHUNK_SIZE) {
            await writer.write(bytes.subarray(off, Math.min(bytes.length, off + CHUNK_SIZE)));
          }
          if (!aborted) await writer.close();
        } catch (wErr) {
          if (!aborted) throw wErr;
        }
      })();
      writePromise.catch(function () {});

      try {
        while (true) {
          var step = await reader.read();
          if (step.done) break;
          var chunk = step.value;
          if (!chunk || !chunk.byteLength) continue;
          total += chunk.byteLength;
          if (total > limit) {
            aborted = true;
            await reader.cancel().catch(function () {});
            await writer.abort().catch(function () {});
            throw new Error('解压后的表格条目超过大小限制');
          }
          chunks.push(chunk);
        }
        await writePromise;
      } catch (err) {
        aborted = true;
        await reader.cancel().catch(function () {});
        await writer.abort().catch(function () {});
        throw err;
      }

      var out = new Uint8Array(total);
      var pos = 0;
      for (var i = 0; i < chunks.length; i++) {
        out.set(chunks[i], pos);
        pos += chunks[i].byteLength;
      }
      return out;
    }
    if (typeof require === 'function') {
      var zlib = require('zlib');
      var buf = zlib.inflateRawSync(bytes, { maxOutputLength: limit });
      return new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength);
    }
    throw new Error('当前环境缺少 deflate-raw 解压能力');
  }

  function readU16(bytes, off) {
    return bytes[off] | (bytes[off + 1] << 8);
  }

  function readU32(bytes, off) {
    return (bytes[off] | (bytes[off + 1] << 8) | (bytes[off + 2] << 16) | (bytes[off + 3] << 24)) >>> 0;
  }

  function readI32(bytes, off) {
    return bytes[off] | (bytes[off + 1] << 8) | (bytes[off + 2] << 16) | (bytes[off + 3] << 24);
  }

  async function unzipEntries(bytes) {
    var files = Object.create(null);
    var eocdOffset = -1;
    var minSearch = Math.max(0, bytes.length - 65557);
    for (var p = bytes.length - 22; p >= minSearch; p--) {
      if (bytes[p] === 0x50 && bytes[p + 1] === 0x4B && bytes[p + 2] === 0x05 && bytes[p + 3] === 0x06) {
        eocdOffset = p;
        break;
      }
    }

    var decoder = new TextDecoder('utf-8');
    var entries = [];

    if (eocdOffset >= 0) {
      var totalEntries = readU16(bytes, eocdOffset + 10);
      var cdSize = readU32(bytes, eocdOffset + 12);
      var cdOffset = readU32(bytes, eocdOffset + 16);
      if (totalEntries > MAX_XLSX_ENTRIES) throw new Error('压缩包条目过多');
      var pos = cdOffset;
      var cdEnd = Math.min(bytes.length, cdOffset + cdSize);
      for (var idx = 0; idx < totalEntries && pos + 46 <= cdEnd; idx++) {
        if (readU32(bytes, pos) !== 0x02014B50) break;
        var method = readU16(bytes, pos + 10);
        var compSize = readU32(bytes, pos + 20);
        var uncompSize = readU32(bytes, pos + 24);
        var nameLen = readU16(bytes, pos + 28);
        var extraLen = readU16(bytes, pos + 30);
        var commentLen = readU16(bytes, pos + 32);
        var lfhOffset = readU32(bytes, pos + 42);
        var name = decoder.decode(bytes.subarray(pos + 46, pos + 46 + nameLen));
        entries.push({ name: name, method: method, compSize: compSize, uncompSize: uncompSize, lfhOffset: lfhOffset });
        pos += 46 + nameLen + extraLen + commentLen;
      }
    } else {
      // Fallback: walk local file headers
      var cursor = 0;
      while (cursor + 30 <= bytes.length && entries.length < MAX_XLSX_ENTRIES) {
        if (readU32(bytes, cursor) !== 0x04034B50) break;
        var lMethod = readU16(bytes, cursor + 8);
        var lComp = readU32(bytes, cursor + 18);
        var lUncomp = readU32(bytes, cursor + 22);
        var lNameLen = readU16(bytes, cursor + 26);
        var lExtraLen = readU16(bytes, cursor + 28);
        var lName = decoder.decode(bytes.subarray(cursor + 30, cursor + 30 + lNameLen));
        entries.push({ name: lName, method: lMethod, compSize: lComp, uncompSize: lUncomp, lfhOffset: cursor });
        cursor += 30 + lNameLen + lExtraLen + lComp;
      }
    }

    var cumulativeBytes = 0;
    for (var i = 0; i < entries.length; i++) {
      var ent = entries[i];
      if (!ent.name || ent.name.endsWith('/')) continue;
      if (ent.uncompSize > MAX_UNCOMPRESSED_ENTRY) throw new Error('表格内部文件超过 32 MiB 限制');
      var lfh = ent.lfhOffset;
      if (lfh + 30 > bytes.length || readU32(bytes, lfh) !== 0x04034B50) continue;
      var fnLen = readU16(bytes, lfh + 26);
      var exLen = readU16(bytes, lfh + 28);
      var dataStart = lfh + 30 + fnLen + exLen;
      var dataEnd = dataStart + ent.compSize;
      if (dataEnd > bytes.length) continue;
      var slice = bytes.subarray(dataStart, dataEnd);
      if (ent.method === 0) {
        cumulativeBytes += slice.byteLength;
        if (slice.byteLength > MAX_UNCOMPRESSED_ENTRY || cumulativeBytes > MAX_UNCOMPRESSED_TOTAL) {
          throw new Error('压缩包解压总大小超过 64 MiB 限制');
        }
        files[ent.name] = slice;
      } else if (ent.method === 8) {
        var remainingBudget = MAX_UNCOMPRESSED_TOTAL - cumulativeBytes;
        if (remainingBudget <= 0) {
          throw new Error('压缩包解压总大小超过 64 MiB 限制');
        }
        var inflated = await inflateRaw(slice, Math.min(MAX_UNCOMPRESSED_ENTRY, remainingBudget));
        cumulativeBytes += inflated.byteLength;
        if (cumulativeBytes > MAX_UNCOMPRESSED_TOTAL) {
          throw new Error('压缩包解压总大小超过 64 MiB 限制');
        }
        files[ent.name] = inflated;
      }
    }
    return files;
  }

  function parseSharedStrings(xmlText) {
    var list = [];
    if (!xmlText) return list;
    var siRe = /<(?:\w+:)?si(?:\s[^>]*)?>([\s\S]*?)<\/(?:\w+:)?si>/g;
    var tRe = /<(?:\w+:)?t(?:\s[^>]*)?>([\s\S]*?)<\/(?:\w+:)?t>/g;
    var m;
    while ((m = siRe.exec(xmlText)) !== null) {
      var inner = m[1];
      var text = '';
      var tm;
      tRe.lastIndex = 0;
      var foundT = false;
      while ((tm = tRe.exec(inner)) !== null) {
        foundT = true;
        text += decodeXmlEntities(tm[1]);
      }
      if (!foundT) text = decodeXmlEntities(inner.replace(/<[^>]+>/g, ''));
      list.push(text);
    }
    return list;
  }

  function colLettersToIndex(letters) {
    var col = 0;
    for (var i = 0; i < letters.length; i++) {
      var code = letters.charCodeAt(i);
      if (code >= 65 && code <= 90) col = col * 26 + (code - 64);
      else if (code >= 97 && code <= 122) col = col * 26 + (code - 96);
    }
    return col - 1;
  }

  function resolveZipTarget(target) {
    if (!target) return '';
    var clean = String(target).replace(/^\/+/, '');
    if (clean.startsWith('xl/')) return clean;
    if (clean.startsWith('../')) return clean.replace(/^(\.\.\/)+/, '');
    return 'xl/' + clean;
  }

  function listWorkbookSheets(files, decoder) {
    var wbRaw = files['xl/workbook.xml'];
    var relsRaw = files['xl/_rels/workbook.xml.rels'];
    var relMap = Object.create(null);
    if (relsRaw) {
      var relXml = decoder.decode(relsRaw);
      var relRe = /<(?:\w+:)?Relationship\s+([^>]+?)\/?\s*>/g;
      var rm;
      while ((rm = relRe.exec(relXml)) !== null) {
        var ra = parseXmlAttrs(rm[1]);
        if (ra.Id && ra.Target) {
          relMap[ra.Id] = resolveZipTarget(ra.Target);
        }
      }
    }

    var sheets = [];
    if (wbRaw) {
      var wbXml = decoder.decode(wbRaw);
      var sRe = /<(?:\w+:)?sheet\s+([^>]+?)\/?\s*>/g;
      var sm;
      while ((sm = sRe.exec(wbXml)) !== null) {
        var sa = parseXmlAttrs(sm[1]);
        var rid = sa['r:id'] || sa.id || '';
        var path = relMap[rid] || ('xl/worksheets/sheet' + (sheets.length + 1) + '.xml');
        if (files[path]) {
          sheets.push({ name: sa.name || ('Sheet' + (sheets.length + 1)), path: path });
        }
      }
    }

    if (sheets.length === 0) {
      Object.keys(files)
        .filter(function (k) { return /^xl\/worksheets\/sheet\d+\.xml$/i.test(k); })
        .sort()
        .forEach(function (path, idx) {
          sheets.push({ name: 'Sheet' + (idx + 1), path: path });
        });
    }
    return sheets;
  }

  function parseWorksheetXml(xmlText, sharedStrings) {
    var rows = [];
    var rowRe = /<(?:\w+:)?row(?:\s([^>]*))?>([\s\S]*?)<\/(?:\w+:)?row>/g;
    var cellRe = /<(?:\w+:)?c(?:\s([^>]*))?(?:\/>|>([\s\S]*?)<\/(?:\w+:)?c>)/g;
    var rm;
    while ((rm = rowRe.exec(xmlText)) !== null) {
      var rowAttrs = parseXmlAttrs(rm[1] || '');
      var explicitRow = rowAttrs.r ? parseInt(rowAttrs.r, 10) - 1 : rows.length;
      var rowIdx = explicitRow >= 0 ? explicitRow : rows.length;
      while (rows.length <= rowIdx) rows.push([]);
      var rowArr = rows[rowIdx];

      var inner = rm[2] || '';
      cellRe.lastIndex = 0;
      var cm;
      var fallbackCol = 0;
      while ((cm = cellRe.exec(inner)) !== null) {
        var cAttrs = parseXmlAttrs(cm[1] || '');
        var cellBody = cm[2] || '';
        var colIdx = fallbackCol;
        if (cAttrs.r) {
          var coord = /^([A-Za-z]+)/.exec(cAttrs.r);
          if (coord) colIdx = colLettersToIndex(coord[1]);
        }
        fallbackCol = colIdx + 1;

        var type = cAttrs.t || '';
        var val = '';
        if (type === 'inlineStr') {
          var isTexts = [];
          var itRe = /<(?:\w+:)?t(?:\s[^>]*)?>([\s\S]*?)<\/(?:\w+:)?t>/g;
          var itm;
          while ((itm = itRe.exec(cellBody)) !== null) {
            isTexts.push(decodeXmlEntities(itm[1]));
          }
          val = isTexts.join('');
        } else {
          var vMatch = /<(?:\w+:)?v(?:\s[^>]*)?>([\s\S]*?)<\/(?:\w+:)?v>/.exec(cellBody);
          var rawV = vMatch ? decodeXmlEntities(vMatch[1]) : '';
          if (type === 's') {
            var sIdx = parseInt(rawV, 10);
            val = Number.isInteger(sIdx) && sIdx >= 0 && sIdx < sharedStrings.length ? sharedStrings[sIdx] : '';
          } else if (type === 'b') {
            val = rawV === '1' ? true : false;
          } else if (type === 'str' || type === 'e') {
            val = rawV;
          } else {
            val = normalizeScalar(rawV);
          }
        }
        rowArr[colIdx] = val;
      }
    }
    return rows;
  }

  async function parseXlsxBuffer(bytes, options) {
    var decoder = new TextDecoder('utf-8');
    var files = await unzipEntries(bytes);
    var sharedStrings = files['xl/sharedStrings.xml']
      ? parseSharedStrings(decoder.decode(files['xl/sharedStrings.xml']))
      : [];
    var sheets = listWorkbookSheets(files, decoder);
    if (sheets.length === 0) {
      throw new Error('XLSX 中未找到工作表');
    }
    var wantedName = options && options.sheetName ? String(options.sheetName) : '';
    var chosen = sheets.find(function (s) { return s.name === wantedName; }) || sheets[0];
    var sheetXml = decoder.decode(files[chosen.path]);
    var grid = parseWorksheetXml(sheetXml, sharedStrings);
    var ds = gridToDataset(grid, options && options.maxRows);
    return {
      format: 'xlsx',
      sheets: sheets.map(function (s) { return s.name; }),
      activeSheet: chosen.name,
      columns: ds.columns,
      rows: ds.rows,
      totalRows: ds.totalRows,
      truncated: ds.truncated,
    };
  }

  function parseHtmlTableXls(text, options) {
    var trRe = /<tr(?:\s[^>]*)?>([\s\S]*?)<\/tr>/gi;
    var tdRe = /<(?:td|th)(?:\s[^>]*)?>([\s\S]*?)<\/(?:td|th)>/gi;
    var grid = [];
    var trm;
    while ((trm = trRe.exec(text)) !== null) {
      var row = [];
      tdRe.lastIndex = 0;
      var tdm;
      while ((tdm = tdRe.exec(trm[1])) !== null) {
        var clean = decodeXmlEntities(tdm[1].replace(/<[^>]+>/g, '')).trim();
        row.push(clean);
      }
      if (row.length > 0) grid.push(row);
    }
    var ds = gridToDataset(grid, options && options.maxRows);
    return {
      format: 'xls-html',
      sheets: ['Sheet1'],
      activeSheet: 'Sheet1',
      columns: ds.columns,
      rows: ds.rows,
      totalRows: ds.totalRows,
      truncated: ds.truncated,
    };
  }

  function parseSpreadsheetMlXml(text, options) {
    var sheets = [];
    var wsRe = /<(?:\w+:)?Worksheet\s+([^>]*)>([\s\S]*?)<\/(?:\w+:)?Worksheet>/gi;
    var wsm;
    while ((wsm = wsRe.exec(text)) !== null) {
      var attrs = parseXmlAttrs(wsm[1]);
      var sName = attrs['ss:Name'] || attrs.Name || ('Sheet' + (sheets.length + 1));
      sheets.push({ name: sName, body: wsm[2] });
    }
    if (sheets.length === 0) sheets.push({ name: 'Sheet1', body: text });
    var wantedName = options && options.sheetName ? String(options.sheetName) : '';
    var chosen = sheets.find(function (s) { return s.name === wantedName; }) || sheets[0];

    var grid = [];
    var rowRe = /<(?:\w+:)?Row(?:\s[^>]*)?>([\s\S]*?)<\/(?:\w+:)?Row>/gi;
    var cellRe = /<(?:\w+:)?Cell(?:\s([^>]*))?(?:\/>|>([\s\S]*?)<\/(?:\w+:)?Cell>)/gi;
    var rm;
    while ((rm = rowRe.exec(chosen.body)) !== null) {
      var row = [];
      cellRe.lastIndex = 0;
      var cm;
      var colIdx = 0;
      while ((cm = cellRe.exec(rm[1])) !== null) {
        var cAttrs = parseXmlAttrs(cm[1] || '');
        var explicitIdx = cAttrs['ss:Index'] || cAttrs.Index;
        if (explicitIdx) colIdx = Math.max(0, parseInt(explicitIdx, 10) - 1);
        var dataM = /<(?:\w+:)?Data(?:\s[^>]*)?>([\s\S]*?)<\/(?:\w+:)?Data>/i.exec(cm[2] || '');
        row[colIdx] = dataM ? decodeXmlEntities(dataM[1]) : '';
        colIdx += 1;
      }
      grid.push(row);
    }
    var ds = gridToDataset(grid, options && options.maxRows);
    return {
      format: 'xls-xml',
      sheets: sheets.map(function (s) { return s.name; }),
      activeSheet: chosen.name,
      columns: ds.columns,
      rows: ds.rows,
      totalRows: ds.totalRows,
      truncated: ds.truncated,
    };
  }

  function decodeRkNumber(rk) {
    var div100 = (rk & 1) !== 0;
    var isInt = (rk & 2) !== 0;
    var val;
    if (isInt) {
      val = rk >> 2;
    } else {
      var buf = new ArrayBuffer(8);
      var view = new DataView(buf);
      view.setUint32(0, 0, true);
      view.setUint32(4, rk & 0xFFFFFFFC, true);
      val = view.getFloat64(0, true);
    }
    return div100 ? val / 100 : val;
  }

  function decodeBiffString(bytes, offset, end, twoByteLen) {
    var pos = offset;
    if (pos + (twoByteLen ? 2 : 1) + 1 > end) return { text: '', next: end };
    var charCount = twoByteLen ? readU16(bytes, pos) : bytes[pos];
    pos += twoByteLen ? 2 : 1;
    var flags = bytes[pos];
    pos += 1;
    var isUtf16 = (flags & 0x01) !== 0;
    var hasAsian = (flags & 0x04) !== 0;
    var hasRich = (flags & 0x08) !== 0;
    var richRuns = 0;
    var asianBytes = 0;
    if (hasRich && pos + 2 <= end) {
      richRuns = readU16(bytes, pos);
      pos += 2;
    }
    if (hasAsian && pos + 4 <= end) {
      asianBytes = readU32(bytes, pos);
      pos += 4;
    }
    var out = '';
    var remaining = charCount;
    var byteLen = remaining * (isUtf16 ? 2 : 1);
    var avail = Math.min(byteLen, Math.max(0, end - pos));
    if (isUtf16) {
      out = new TextDecoder('utf-16le').decode(bytes.subarray(pos, pos + avail));
    } else {
      for (var i = 0; i < avail; i++) out += String.fromCharCode(bytes[pos + i]);
    }
    pos += avail + richRuns * 4 + asianBytes;
    return { text: out, next: Math.min(end, pos) };
  }

  function extractOle2WorkbookStream(bytes) {
    var sectorShift = readU16(bytes, 30);
    var sectorSize = 1 << sectorShift;
    var dirStart = readI32(bytes, 48);
    var fatSectorsCount = readU32(bytes, 44);
    var difatFirst = readI32(bytes, 68);
    var difatCount = readU32(bytes, 72);

    function sectorOffset(sid) {
      return 512 + sid * sectorSize;
    }

    function readSector(sid) {
      var start = sectorOffset(sid);
      if (start < 512 || start + sectorSize > bytes.length) return null;
      return bytes.subarray(start, start + sectorSize);
    }

    var fatSids = [];
    for (var i = 0; i < 109 && fatSids.length < fatSectorsCount; i++) {
      var sid = readI32(bytes, 76 + i * 4);
      if (sid >= 0) fatSids.push(sid);
    }
    var curDifat = difatFirst;
    for (var d = 0; d < difatCount && curDifat >= 0; d++) {
      var dSec = readSector(curDifat);
      if (!dSec) break;
      var entriesPerSec = (sectorSize >>> 2) - 1;
      for (var j = 0; j < entriesPerSec && fatSids.length < fatSectorsCount; j++) {
        var fSid = readI32(dSec, j * 4);
        if (fSid >= 0) fatSids.push(fSid);
      }
      curDifat = readI32(dSec, sectorSize - 4);
    }

    var fat = [];
    for (var f = 0; f < fatSids.length; f++) {
      var fSec = readSector(fatSids[f]);
      if (!fSec) continue;
      for (var k = 0; k + 4 <= fSec.length; k += 4) {
        fat.push(readI32(fSec, k));
      }
    }

    function readChain(startSid, maxBytes) {
      var chunks = [];
      var total = 0;
      var visited = Object.create(null);
      var sid = startSid;
      while (sid >= 0 && !visited[sid] && chunks.length < 65536) {
        visited[sid] = true;
        var sec = readSector(sid);
        if (!sec) break;
        chunks.push(sec);
        total += sec.length;
        if (maxBytes && total >= maxBytes) break;
        sid = sid < fat.length ? fat[sid] : -2;
      }
      var out = new Uint8Array(maxBytes ? Math.min(total, maxBytes) : total);
      var offset = 0;
      for (var c = 0; c < chunks.length && offset < out.length; c++) {
        var copyLen = Math.min(chunks[c].length, out.length - offset);
        out.set(chunks[c].subarray(0, copyLen), offset);
        offset += copyLen;
      }
      return out;
    }

    var dirBytes = readChain(dirStart);
    for (var pos = 0; pos + 128 <= dirBytes.length; pos += 128) {
      var nameLen = readU16(dirBytes, pos + 64);
      var type = dirBytes[pos + 66];
      if (type !== 2 || nameLen < 2 || nameLen > 64) continue;
      var name = new TextDecoder('utf-16le').decode(dirBytes.subarray(pos, pos + nameLen - 2));
      if (name === 'Workbook' || name === 'Book') {
        var streamStart = readI32(dirBytes, pos + 116);
        var streamSize = readU32(dirBytes, pos + 120);
        if (streamSize > MAX_UNCOMPRESSED_ENTRY) throw new Error('XLS 工作簿超过 32 MiB 限制');
        return readChain(streamStart, streamSize);
      }
    }
    throw new Error('XLS 中未找到 Workbook 数据流');
  }

  function parseBiff8Workbook(bytes, options) {
    var stream = extractOle2WorkbookStream(bytes);
    var dv = new DataView(stream.buffer, stream.byteOffset, stream.byteLength);
    var records = [];
    var pos = 0;
    while (pos + 4 <= stream.length) {
      var recId = readU16(stream, pos);
      var recLen = readU16(stream, pos + 2);
      pos += 4;
      if (pos + recLen > stream.length) break;
      if (recId === 0x002F) {
        throw new Error('不支持加密的 .xls 文件，请解密或另存为 .xlsx/.csv');
      }
      records.push({ id: recId, start: pos, len: recLen });
      pos += recLen;
    }

    var sst = [];
    var boundSheets = [];
    for (var i = 0; i < records.length; i++) {
      var r = records[i];
      if (r.id === 0x0085 && r.len >= 8) {
        var bofOffset = readU32(stream, r.start);
        var sheetType = stream[r.start + 5];
        if (sheetType === 0x00) {
          var sName = decodeBiffString(stream, r.start + 6, r.start + r.len, false).text || ('Sheet' + (boundSheets.length + 1));
          boundSheets.push({ name: sName, bofOffset: bofOffset });
        }
      } else if (r.id === 0x00FC && r.len >= 8) {
        var uniqueCount = readU32(stream, r.start + 4);
        var sstChunks = [stream.subarray(r.start + 8, r.start + r.len)];
        var j = i + 1;
        while (j < records.length && records[j].id === 0x003C) {
          sstChunks.push(stream.subarray(records[j].start, records[j].start + records[j].len));
          j += 1;
        }
        // Simple flattened SST parse across non-split string boundaries
        var totalLen = sstChunks.reduce(function (acc, c) { return acc + c.length; }, 0);
        var flat = new Uint8Array(totalLen);
        var off = 0;
        for (var k = 0; k < sstChunks.length; k++) {
          flat.set(sstChunks[k], off);
          off += sstChunks[k].length;
        }
        var sp = 0;
        while (sst.length < uniqueCount && sp + 3 <= flat.length) {
          var dec = decodeBiffString(flat, sp, flat.length, true);
          sst.push(dec.text);
          if (dec.next <= sp) break;
          sp = dec.next;
        }
      }
    }

    if (boundSheets.length === 0) {
      throw new Error('未能解析旧版 BIFF .xls 工作表，建议另存为 .xlsx 或 .csv');
    }
    var wantedName = options && options.sheetName ? String(options.sheetName) : '';
    var chosen = boundSheets.find(function (s) { return s.name === wantedName; }) || boundSheets[0];

    // Scan records starting from chosen.bofOffset until EOF (0x000A)
    var grid = [];
    var inSheet = false;
    for (var idx = 0; idx < records.length; idx++) {
      var rec = records[idx];
      var recHeaderOff = rec.start - 4;
      if (!inSheet) {
        if (recHeaderOff >= chosen.bofOffset && rec.id === 0x0809) {
          inSheet = true;
        }
        continue;
      }
      if (rec.id === 0x000A) break;
      var s = rec.start;
      var e = rec.start + rec.len;
      if (rec.id === 0x0203 && rec.len >= 14) {
        var rN = readU16(stream, s);
        var cN = readU16(stream, s + 2);
        var num = dv.getFloat64(s + 6, true);
        if (!grid[rN]) grid[rN] = [];
        grid[rN][cN] = num;
      } else if (rec.id === 0x027E && rec.len >= 10) {
        var rRk = readU16(stream, s);
        var cRk = readU16(stream, s + 2);
        if (!grid[rRk]) grid[rRk] = [];
        grid[rRk][cRk] = decodeRkNumber(readU32(stream, s + 6));
      } else if (rec.id === 0x00BD && rec.len >= 6) {
        var rMrk = readU16(stream, s);
        var cFirst = readU16(stream, s + 2);
        if (!grid[rMrk]) grid[rMrk] = [];
        var mPos = s + 4;
        var colCursor = cFirst;
        while (mPos + 6 <= e - 2) {
          grid[rMrk][colCursor] = decodeRkNumber(readU32(stream, mPos + 2));
          mPos += 6;
          colCursor += 1;
        }
      } else if (rec.id === 0x00FD && rec.len >= 10) {
        var rLs = readU16(stream, s);
        var cLs = readU16(stream, s + 2);
        var sstIdx = readU32(stream, s + 6);
        if (!grid[rLs]) grid[rLs] = [];
        grid[rLs][cLs] = sstIdx < sst.length ? sst[sstIdx] : '';
      } else if (rec.id === 0x0204 && rec.len >= 8) {
        var rLb = readU16(stream, s);
        var cLb = readU16(stream, s + 2);
        var lbl = decodeBiffString(stream, s + 6, e, true).text;
        if (!grid[rLb]) grid[rLb] = [];
        grid[rLb][cLb] = lbl;
      } else if (rec.id === 0x0205 && rec.len >= 8) {
        var rBe = readU16(stream, s);
        var cBe = readU16(stream, s + 2);
        var isErr = stream[s + 7] !== 0;
        if (!grid[rBe]) grid[rBe] = [];
        grid[rBe][cBe] = isErr ? '' : (stream[s + 6] !== 0);
      } else if (rec.id === 0x0006 && rec.len >= 20) {
        var rFm = readU16(stream, s);
        var cFm = readU16(stream, s + 2);
        if (!grid[rFm]) grid[rFm] = [];
        if (stream[s + 12] === 0xFF && stream[s + 13] === 0xFF) {
          var kind = stream[s + 6];
          if (kind === 1) grid[rFm][cFm] = stream[s + 8] !== 0;
          else if (kind === 0 && idx + 1 < records.length && records[idx + 1].id === 0x0207) {
            var strRec = records[idx + 1];
            grid[rFm][cFm] = decodeBiffString(stream, strRec.start, strRec.start + strRec.len, true).text;
          }
        } else {
          grid[rFm][cFm] = dv.getFloat64(s + 6, true);
        }
      }
    }

    var ds = gridToDataset(grid, options && options.maxRows);
    return {
      format: 'xls-biff8',
      sheets: boundSheets.map(function (s) { return s.name; }),
      activeSheet: chosen.name,
      columns: ds.columns,
      rows: ds.rows,
      totalRows: ds.totalRows,
      truncated: ds.truncated,
    };
  }

  function applyMaxRowsToDataset(ds, maxRows, format) {
    var limit = Math.max(10, Math.min(50000, parseInt(maxRows, 10) || DEFAULT_MAX_ROWS));
    var rows = Array.isArray(ds.rows) ? ds.rows : [];
    var totalRows = rows.length;
    var truncated = totalRows > limit;
    return {
      format: format,
      sheets: ['Sheet1'],
      activeSheet: 'Sheet1',
      columns: Array.isArray(ds.columns) ? ds.columns : [],
      rows: truncated ? rows.slice(0, limit) : rows,
      totalRows: totalRows,
      truncated: truncated,
    };
  }

  async function parseSpreadsheetBuffer(buffer, fileName, options) {
    var bytes = toUint8Array(buffer);
    var name = String(fileName || 'dataset.csv').toLowerCase();
    var maxRows = options && options.maxRows ? options.maxRows : DEFAULT_MAX_ROWS;
    var charts = getChartsModel();

    var isZipMagic = bytes.length >= 4 && bytes[0] === 0x50 && bytes[1] === 0x4B && (bytes[2] === 0x03 || bytes[2] === 0x05);
    var isOle2Magic =
      bytes.length >= 8 &&
      bytes[0] === 0xD0 && bytes[1] === 0xCF && bytes[2] === 0x11 && bytes[3] === 0xE0 &&
      bytes[4] === 0xA1 && bytes[5] === 0xB1 && bytes[6] === 0x1A && bytes[7] === 0xE1;

    if (isZipMagic || name.endsWith('.xlsx')) {
      if (!isZipMagic) throw new Error('无效的 .xlsx 文件头');
      return parseXlsxBuffer(bytes, { maxRows: maxRows, sheetName: options && options.sheetName });
    }

    if (isOle2Magic) {
      return parseBiff8Workbook(bytes, { maxRows: maxRows, sheetName: options && options.sheetName });
    }

    var text = decodeTextBuffer(bytes);
    if (name.endsWith('.xls')) {
      var trimmed = text.trim();
      if (/<Workbook[\s>]/i.test(trimmed) || /<Worksheet[\s>]/i.test(trimmed)) {
        return parseSpreadsheetMlXml(text, { maxRows: maxRows, sheetName: options && options.sheetName });
      }
      if (/<table[\s>]/i.test(trimmed) || /<tr[\s>]/i.test(trimmed)) {
        return parseHtmlTableXls(text, { maxRows: maxRows });
      }
    }

    if (!charts || typeof charts.parseDatasetText !== 'function') {
      throw new Error('CSV/TSV 解析器 charts.js 未加载');
    }
    var extHint = name.endsWith('.json')
      ? '.json'
      : (name.endsWith('.tsv') || text.indexOf('\t') >= 0 && text.indexOf(',') < 0 ? '.tsv' : '.csv');
    var parsed = charts.parseDatasetText(extHint, text);
    return applyMaxRowsToDataset(parsed, maxRows, extHint.slice(1));
  }

  var api = {
    DEFAULT_MAX_ROWS: DEFAULT_MAX_ROWS,
    parseSpreadsheetBuffer: parseSpreadsheetBuffer,
    parseXlsxBuffer: parseXlsxBuffer,
    parseBiff8Workbook: parseBiff8Workbook,
    gridToDataset: gridToDataset,
  };

  global.CodyncXlsx = api;
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  }
})(typeof window !== 'undefined' ? window : globalThis);
