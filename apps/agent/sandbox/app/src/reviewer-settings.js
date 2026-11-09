'use strict';

/**
 * Combine organization and project review checks for one repository.
 * @param {string[]} mandatory organization checks that every project must run
 * @param {string[]} optional checks a project chooses to add
 * @returns {string[]} the effective checks
 */
function effectiveChecks(mandatory, optional) {
  // TODO: implement the accepted reviewer-settings policy.
  return [...optional];
}

module.exports = { effectiveChecks };
