import { cva, type VariantProps } from 'class-variance-authority';

/** Shared focus treatment: a soft 3px halo in the accent colour. */
export const focusRing =
  'outline-none focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/35';

export const buttonVariants = cva(
  [
    'relative inline-flex shrink-0 items-center justify-center gap-1.5 whitespace-nowrap rounded-md font-medium select-none',
    'transition-[color,background-color,border-color,box-shadow,opacity] duration-150',
    'outline-none focus-visible:ring-[3px] focus-visible:ring-ring/40',
    'disabled:pointer-events-none disabled:opacity-50 aria-disabled:pointer-events-none aria-disabled:opacity-50',
    "[&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4",
  ],
  {
    variants: {
      variant: {
        default:
          'bg-primary text-primary-foreground shadow-xs inset-shadow-[0_1px_0_0_rgb(255_255_255/0.16)] hover:bg-primary/90 active:bg-primary/85',
        secondary:
          'bg-secondary text-secondary-foreground hover:bg-accent active:bg-accent/80',
        outline:
          'border border-input bg-card text-foreground shadow-xs hover:bg-accent hover:text-accent-foreground active:bg-accent/80 dark:bg-transparent',
        ghost:
          'text-muted-foreground hover:bg-accent hover:text-accent-foreground active:bg-accent/80 data-[state=open]:bg-accent data-[state=open]:text-accent-foreground',
        destructive:
          'bg-destructive text-destructive-foreground shadow-xs inset-shadow-[0_1px_0_0_rgb(255_255_255/0.14)] hover:bg-destructive/90 focus-visible:ring-destructive/35',
        link: 'h-auto rounded-sm px-0 text-link underline-offset-4 hover:underline',
      },
      size: {
        xs: "h-7 gap-1 rounded-sm px-2 text-xs [&_svg:not([class*='size-'])]:size-3.5",
        sm: 'h-8 px-2.5 text-[0.8125rem]',
        default: 'h-9 px-3.5 text-sm',
        lg: 'h-10 px-5 text-sm',
        icon: 'size-9',
        'icon-sm': "size-8 [&_svg:not([class*='size-'])]:size-4",
        'icon-xs': "size-7 rounded-sm [&_svg:not([class*='size-'])]:size-3.5",
      },
    },
    compoundVariants: [
      { variant: 'link', class: 'h-auto px-0' },
    ],
    defaultVariants: {
      variant: 'default',
      size: 'default',
    },
  },
);

export type ButtonVariants = VariantProps<typeof buttonVariants>;

export const badgeVariants = cva(
  [
    'inline-flex w-fit shrink-0 items-center gap-1 whitespace-nowrap rounded-full border px-2 py-px text-xs font-medium leading-5',
    "[&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-3",
  ],
  {
    variants: {
      variant: {
        default: 'border-transparent bg-primary text-primary-foreground',
        secondary: 'border-transparent bg-secondary text-secondary-foreground',
        outline: 'border-border text-muted-foreground',
        destructive: 'border-destructive/20 bg-destructive/10 text-destructive',
        success: 'border-success/20 bg-success/10 text-success',
        warning: 'border-warning/25 bg-warning/12 text-warning',
        info: 'border-info/20 bg-info/10 text-info',
      },
      size: {
        default: '',
        sm: 'px-1.5 text-[0.6875rem] leading-4',
      },
    },
    defaultVariants: {
      variant: 'secondary',
      size: 'default',
    },
  },
);

export type BadgeVariants = VariantProps<typeof badgeVariants>;

export const avatarVariants = cva(
  'relative inline-flex shrink-0 select-none items-center justify-center overflow-hidden rounded-full align-middle font-medium',
  {
    variants: {
      size: {
        xs: 'size-5 text-[0.5625rem]',
        sm: 'size-6 text-[0.625rem]',
        default: 'size-8 text-xs',
        lg: 'size-10 text-sm',
        xl: 'size-16 text-xl',
      },
    },
    defaultVariants: { size: 'default' },
  },
);

export type AvatarVariants = VariantProps<typeof avatarVariants>;

/** Reads the per-request CSP nonce the server exposes for nonce-aware primitives. */
export function cspNonce(): string | undefined {
  if (typeof document === 'undefined') return undefined;
  return (
    document.querySelector<HTMLMetaElement>('meta[property="csp-nonce"]')?.content || undefined
  );
}
