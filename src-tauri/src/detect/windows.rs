//! Windows: пока общий путь через sysinfo.

use sysinfo::System;

use crate::catalog::Proc;

pub(super) fn processes(sys: &mut System) -> Vec<Proc> {
    super::refresh(sys);
    super::collect(sys)
}
