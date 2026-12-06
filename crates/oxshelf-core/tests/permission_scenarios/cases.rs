// BookStack v26.09.3 permission scenario inputs, adapted under MIT (see NOTICE).

// This list drives the named tests and the live JSON runner.
macro_rules! scenarios {
    ($emit:ident) => {
        $emit! {
            entity_role {
                test_01_explicit_allow => (&[], None, Admin, &[(P, 0, false), (P, 1, true)], true);
                test_02_explicit_deny => (&[], None, Admin, &[(P, 0, false), (P, 1, false)], false);
                test_03_same_level_conflicting => (&[], Some(&[]), Admin, &[(P, 0, false), (P, 1, false), (P, 2, true)], true);
                test_20_inherit_allow => (&[], None, Admin, &[(C, 0, false), (C, 1, true)], true);
                test_21_inherit_deny => (&[], None, Admin, &[(C, 0, false), (C, 1, false)], false);
                test_22_same_level_conflict_inherit => (&[], Some(&[]), Admin, &[(C, 0, false), (C, 1, false), (C, 2, true)], true);
                test_30_child_inherit_override_allow => (&[], None, Admin, &[(C, 0, false), (C, 1, false), (P, 1, true)], true);
                test_31_child_inherit_override_deny => (&[], None, Admin, &[(C, 0, false), (C, 1, true), (P, 1, false)], false);
                test_40_multi_role_inherit_conflict_override_deny => (&[], Some(&[]), Admin, &[(C, 0, false), (P, 1, false), (C, 2, true)], true);
                test_41_multi_role_inherit_conflict_retain_allow => (&[], Some(&[]), Admin, &[(C, 0, false), (P, 1, true), (C, 2, false)], true);
                test_50_role_override_allow => (&[], None, Admin, &[(P, 1, true)], true);
                test_51_role_override_deny => (&[All], None, Admin, &[(P, 1, false)], false);
                test_60_inherited_role_override_allow => (&[], None, Admin, &[(C, 1, true)], true);
                test_61_inherited_role_override_deny => (&[All], None, Admin, &[(C, 1, false)], false);
                test_62_inherited_role_override_deny_on_own => (&[Own], None, Reader, &[(C, 1, false)], false);
                test_70_multi_role_inheriting_deny => (&[All], Some(&[]), Admin, &[(P, 2, false)], false);
                test_71_multi_role_inheriting_deny_on_own => (&[Own], Some(&[]), Reader, &[(P, 2, false)], false);
                test_75_multi_role_inherited_deny_via_parent => (&[All], Some(&[]), Admin, &[(C, 2, false)], false);
                test_76_multi_role_inherited_deny_via_parent_on_own => (&[Own], Some(&[]), Reader, &[(C, 2, false)], false);
                test_80_fallback_override_allow => (&[], None, Admin, &[(P, 0, false), (P, 1, true)], true);
                test_81_fallback_override_deny => (&[], None, Admin, &[(P, 0, true), (P, 1, false)], false);
                test_84_fallback_override_allow_multi_role => (&[], Some(&[]), Admin, &[(P, 0, false), (P, 1, true)], true);
                test_85_fallback_override_deny_multi_role => (&[], Some(&[]), Admin, &[(P, 0, true), (P, 1, false)], false);
                test_86_fallback_override_allow_inherit => (&[], None, Admin, &[(C, 0, false), (C, 1, true)], true);
                test_87_fallback_override_deny_inherit => (&[], None, Admin, &[(C, 0, true), (C, 1, false)], false);
                test_88_fallback_override_allow_multi_role_inherit => (&[], Some(&[]), Admin, &[(C, 0, false), (C, 1, true)], true);
                test_89_fallback_override_deny_multi_role_inherit => (&[], Some(&[]), Admin, &[(C, 0, true), (C, 1, false)], false);
                test_90_fallback_overrides_parent_entity_role_deny => (&[], None, Admin, &[(C, 0, false), (P, 0, false), (C, 1, true)], false);
                test_91_fallback_overrides_parent_entity_role_inherit => (&[], None, Admin, &[(B, 0, false), (C, 0, false), (B, 1, true)], false);
            }
            role_content {
                test_01_allow => (&[All], None, Admin, &[], true);
                test_02_deny => (&[], None, Admin, &[], false);
                test_10_allow_on_own_with_own => (&[Own], None, Reader, &[], true);
                test_11_deny_on_other_with_own => (&[Own], None, Editor, &[], false);
                test_20_multiple_role_conflicting_all => (&[All], Some(&[]), Admin, &[], true);
                test_21_multiple_role_conflicting_own => (&[Own], Some(&[]), Reader, &[], true);
            }
        }
    };
}

pub(super) use scenarios;
