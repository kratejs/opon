'use strict';

// Opon: sets up what `run_main_module` does when the main script is already
// running. See src/early.rs.
const {
  prepareMainThreadExecution,
  markBootstrapComplete,
} = require('internal/process/pre_execution');

prepareMainThreadExecution(true);
markBootstrapComplete();
