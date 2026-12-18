<script setup lang="ts">
import { router } from '@inertiajs/vue3';
import { KeyRound, LogOut, Moon, Plug, Settings, Sun, UserRound, UserRoundCog } from 'lucide-vue-next';
import {
  Avatar,
  Button,
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui';
import { useAuth } from '@/composables/useAuth';
import { useTheme } from '@/composables/useTheme';
import { mountUrl } from '@/lib/utils';

const { app, user, isGuest, can } = useAuth();
const { isDark, toggleTheme } = useTheme();

function signOut(): void {
  router.post(mountUrl('/logout'));
}

function onThemeSelect(event: Event): void {
  // Keep the menu open so the change is visible where it was made.
  event.preventDefault();
  void toggleTheme();
}
</script>

<template>
  <div v-if="isGuest || !user" class="flex items-center gap-1.5">
    <Button
      v-if="app?.registrationEnabled"
      variant="ghost"
      size="sm"
      href="/register"
      class="hidden sm:inline-flex"
    >
      Sign up
    </Button>
    <Button variant="outline" size="sm" href="/login">Sign in</Button>
  </div>

  <DropdownMenu v-else>
    <DropdownMenuTrigger>
      <button
        type="button"
        class="rounded-full outline-none transition-shadow hover:ring-4 hover:ring-accent focus-visible:ring-[3px] focus-visible:ring-ring/45 data-[state=open]:ring-4 data-[state=open]:ring-accent"
        aria-label="Account menu"
      >
        <Avatar
          :src="user.avatar_url"
          :name="user.name"
          :initials="user.initials"
          :hue="user.hue"
          size="default"
          class="size-7 text-[0.6875rem]"
        />
      </button>
    </DropdownMenuTrigger>

    <DropdownMenuContent align="end" class="w-60">
      <div class="flex items-center gap-2.5 px-2 py-2">
        <Avatar :src="user.avatar_url" :name="user.name" :initials="user.initials" :hue="user.hue" />
        <div class="flex min-w-0 flex-col">
          <span class="truncate text-[0.8125rem] leading-5 font-medium text-foreground">{{ user.name }}</span>
          <span class="truncate text-xs leading-4 text-muted-foreground">{{ user.email }}</span>
        </div>
      </div>
      <DropdownMenuSeparator />

      <DropdownMenuItem :href="user.profile_url || `/user/${user.slug}`">
        <UserRound aria-hidden="true" />
        Profile
      </DropdownMenuItem>
      <DropdownMenuItem href="/my-account/profile">
        <UserRoundCog aria-hidden="true" />
        My Account
      </DropdownMenuItem>
      <DropdownMenuItem v-if="can('access-api')" href="/my-account/auth#api-tokens">
        <KeyRound aria-hidden="true" />
        API Tokens
      </DropdownMenuItem>
      <DropdownMenuItem v-if="app?.mcpEnabled" href="/my-account/auth#mcp-connections">
        <Plug aria-hidden="true" />
        MCP Server
      </DropdownMenuItem>
      <DropdownMenuItem v-if="user.can_settings" href="/settings">
        <Settings aria-hidden="true" />
        Admin Settings
      </DropdownMenuItem>

      <DropdownMenuSeparator />
      <DropdownMenuItem @select="onThemeSelect">
        <Sun v-if="isDark" aria-hidden="true" />
        <Moon v-else aria-hidden="true" />
        {{ isDark ? 'Light theme' : 'Dark theme' }}
      </DropdownMenuItem>

      <DropdownMenuSeparator />
      <DropdownMenuItem @select="signOut">
        <LogOut aria-hidden="true" />
        Sign Out
      </DropdownMenuItem>
    </DropdownMenuContent>
  </DropdownMenu>
</template>
