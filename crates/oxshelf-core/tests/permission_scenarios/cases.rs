// BookStack v26.09.3 permission scenario inputs, adapted under MIT (see NOTICE).

// This list drives the named tests and the live JSON runner. Each mutation
// corresponds to one upstream helper call and rebuilds before the next step.
macro_rules! scenarios {
    ($emit:ident) => {
        $emit! {
            entity_role {
                test_01_explicit_allow => (&[], None, &[SetRestricted(P, RoleA, true)], true);
                test_02_explicit_deny => (&[], None, &[SetRestricted(P, RoleA, false)], false);
                test_03_same_level_conflicting => (&[], Some(&[]), &[DisableInherited(P), SetRole(P, RoleA, false), SetRole(P, RoleB, true)], true);
                test_20_inherit_allow => (&[], None, &[DisableInherited(C), SetRole(C, RoleA, true)], true);
                test_21_inherit_deny => (&[], None, &[DisableInherited(C), SetRole(C, RoleA, false)], false);
                test_22_same_level_conflict_inherit => (&[], Some(&[]), &[DisableInherited(C), SetRole(C, RoleA, false), SetRole(C, RoleB, true)], true);
                test_30_child_inherit_override_allow => (&[], None, &[DisableInherited(C), SetRole(C, RoleA, false), SetRole(P, RoleA, true)], true);
                test_31_child_inherit_override_deny => (&[], None, &[DisableInherited(C), SetRole(C, RoleA, true), SetRole(P, RoleA, false)], false);
                test_40_multi_role_inherit_conflict_override_deny => (&[], Some(&[]), &[DisableInherited(C), SetRole(P, RoleA, false), SetRole(C, RoleB, true)], true);
                test_41_multi_role_inherit_conflict_retain_allow => (&[], Some(&[]), &[DisableInherited(C), SetRole(P, RoleA, true), SetRole(C, RoleB, false)], true);
                test_50_role_override_allow => (&[], None, &[SetRole(P, RoleA, true)], true);
                test_51_role_override_deny => (&[All], None, &[SetRole(P, RoleA, false)], false);
                test_60_inherited_role_override_allow => (&[], None, &[SetRole(C, RoleA, true)], true);
                test_61_inherited_role_override_deny => (&[All], None, &[SetRole(C, RoleA, false)], false);
                test_62_inherited_role_override_deny_on_own => (&[Own], None, &[SetRole(C, RoleA, false), ChangeOwner(P, Reader)], false);
                test_70_multi_role_inheriting_deny => (&[All], Some(&[]), &[SetRole(P, RoleB, false)], false);
                test_71_multi_role_inheriting_deny_on_own => (&[Own], Some(&[]), &[ChangeOwner(P, Reader), SetRole(P, RoleB, false)], false);
                test_75_multi_role_inherited_deny_via_parent => (&[All], Some(&[]), &[SetRole(C, RoleB, false)], false);
                test_76_multi_role_inherited_deny_via_parent_on_own => (&[Own], Some(&[]), &[ChangeOwner(P, Reader), SetRole(C, RoleB, false)], false);
                test_80_fallback_override_allow => (&[], None, &[SetFallback(P, false), SetRole(P, RoleA, true)], true);
                test_81_fallback_override_deny => (&[], None, &[SetFallback(P, true), SetRole(P, RoleA, false)], false);
                test_84_fallback_override_allow_multi_role => (&[], Some(&[]), &[SetFallback(P, false), SetRole(P, RoleA, true)], true);
                test_85_fallback_override_deny_multi_role => (&[], Some(&[]), &[SetFallback(P, true), SetRole(P, RoleA, false)], false);
                test_86_fallback_override_allow_inherit => (&[], None, &[SetFallback(C, false), SetRole(C, RoleA, true)], true);
                test_87_fallback_override_deny_inherit => (&[], None, &[SetFallback(C, true), SetRole(C, RoleA, false)], false);
                test_88_fallback_override_allow_multi_role_inherit => (&[], Some(&[]), &[SetFallback(C, false), SetRole(C, RoleA, true)], true);
                test_89_fallback_override_deny_multi_role_inherit => (&[], Some(&[]), &[SetFallback(C, true), SetRole(C, RoleA, false)], false);
                test_90_fallback_overrides_parent_entity_role_deny => (&[], None, &[SetFallback(C, false), SetFallback(P, false), SetRole(C, RoleA, true)], false);
                test_91_fallback_overrides_parent_entity_role_inherit => (&[], None, &[SetFallback(B, false), SetFallback(C, false), SetRole(B, RoleA, true)], false);
            }
            role_content {
                test_01_allow => (&[All], None, &[], true);
                test_02_deny => (&[], None, &[], false);
                test_10_allow_on_own_with_own => (&[Own], None, &[ChangeOwner(P, Reader)], true);
                test_11_deny_on_other_with_own => (&[Own], None, &[ChangeOwner(P, Editor)], false);
                test_20_multiple_role_conflicting_all => (&[All], Some(&[]), &[], true);
                test_21_multiple_role_conflicting_own => (&[Own], Some(&[]), &[ChangeOwner(P, Reader)], true);
            }
        }
    };
}

pub(super) use scenarios;
