// The local prototype has one current user; teammates are never selectable identities.
export let currentUserId = "";
export function setCurrentUserId(id) { currentUserId = id || ""; }
