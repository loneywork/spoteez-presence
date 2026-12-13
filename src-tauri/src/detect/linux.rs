//! Linux: sysinfo читает /proc. Игры под Wine/Proton распознаются в `catalog` по `.exe` в аргументах.

use sysinfo::System;

use crate::catalog::Proc;

pub(super) fn processes(sys: &mut System) -> Vec<Proc> {
    super::refresh(sys);
    super::collect(sys)
}
