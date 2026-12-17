<script setup lang="ts">
import { DialogClose, type DialogCloseProps } from 'reka-ui';

const props = withDefaults(defineProps<DialogCloseProps>(), { asChild: true });
</script>

<template>
  <DialogClose data-slot="dialog-close" v-bind="props">
    <slot />
  </DialogClose>
</template>
