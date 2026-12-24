'use strict';

// Opon: in Node this is the package amaro, a build of SWC. Here the engine's
// own parser erases types.
const { transformTypeScript } = internalBinding('opon');

/**
 * @param {string} source
 * @param {{ mode: 'strip-only'|'transform', sourceMap: boolean, filename: string }} options
 * @returns {{ code: string, map: string|undefined }}
 */
function transformSync(source, options) {
  return transformTypeScript(source, options?.mode === 'transform', options?.filename ?? '',
                             options?.sourceMap === true);
}

module.exports = { transformSync };
