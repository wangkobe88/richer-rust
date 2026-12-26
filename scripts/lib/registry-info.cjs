'use strict';
// Rust registry metadata helper (replaces JS point-type-router for Agent tools in richer-rust).
// Source of truth: docs/rust-migration/pointtype-arm-matrix.json (generated from frozen JS oracle).
const fs = require('fs');
const path = require('path');
const MATRIX_PATH = path.resolve(__dirname, '..', '..', 'docs', 'rust-migration', 'pointtype-arm-matrix.json');
const matrix = JSON.parse(fs.readFileSync(MATRIX_PATH, 'utf8'));
const POINT_TYPES = matrix.pointTypes || [];
const FP_ARM_META = JSON.parse(fs.readFileSync(path.join(__dirname, 'fp-arm-meta.json'), 'utf8'));
const VERSIONS = matrix.versions || {};
function assertPointTypeTableShape(cfgPointTypes) {
  if (cfgPointTypes === undefined || cfgPointTypes === null) return null;
  if (typeof cfgPointTypes !== 'object' || Array.isArray(cfgPointTypes)) {
    throw new Error('[pointType] 实验 config.pointTypes 须为对象 {active: {类型 id: 布尔}, cardQuota?: {类型 id: 比例}}');
  }
  const unknownKeys = Object.keys(cfgPointTypes).filter((k) => k !== 'active' && k !== 'cardQuota');
  if (unknownKeys.length) throw new Error('[pointType] 实验 config.pointTypes 携带未知键 ' + unknownKeys.join('/'));
  const active = cfgPointTypes.active;
  if (active === undefined || active === null) return null;
  if (!active || typeof active !== 'object' || Array.isArray(active)) {
    throw new Error('[pointType] 实验 config.pointTypes.active 须为对象 {类型 id: 布尔}');
  }
  const ids = Object.keys(active);
  if (!ids.length) throw new Error('[pointType] 实验 config.pointTypes.active 为空（无覆盖请删除该段）');
  const known = POINT_TYPES.map((t) => t.id);
  for (const id of ids) {
    if (!known.includes(id)) throw new Error('[pointType] 实验 config.pointTypes.active 未知类型 ' + id);
    if (typeof active[id] !== 'boolean') throw new Error('[pointType] 实验 config.pointTypes.active.' + id + ' 须为布尔');
  }
  if (active.normal === false) throw new Error('[pointType] normal 兜底类型不可停用');
  return { ...active };
}
function resolvePointTypeOverride(cfgPointTypes) {
  return assertPointTypeTableShape(cfgPointTypes);
}
function effectivePointTypeActive(override) {
  const out = {};
  for (const type of POINT_TYPES) {
    out[type.id] = override && Object.prototype.hasOwnProperty.call(override, type.id)
      ? override[type.id] === true
      : type.active !== false;
  }
  return out;
}
function armMeta(code) { return FP_ARM_META[code] || { label: null, line: null }; }
module.exports = {
  POINT_TYPES,
  POINT_TYPE_VERSION: VERSIONS.POINT_TYPE_VERSION,
  SELL_POINT_TYPE_VERSION: VERSIONS.SELL_POINT_TYPE_VERSION,
  FACTOR_PREBUY_VERSION: VERSIONS.FACTOR_PREBUY_VERSION,
  gateCount: matrix.gateArms.count,
  activationOnly: 117,
  armMeta,
  resolvePointTypeOverride,
  effectivePointTypeActive,
};
