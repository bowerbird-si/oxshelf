FROM composer:2 AS composer
FROM php:8.4-cli-bookworm

RUN apt-get update \
    && apt-get install -y --no-install-recommends git unzip libfreetype6-dev libjpeg62-turbo-dev libonig-dev libpng-dev libzip-dev \
    && docker-php-ext-configure gd --with-freetype --with-jpeg \
    && docker-php-ext-install -j4 gd mbstring pdo_mysql zip \
    && rm -rf /var/lib/apt/lists/*

COPY --from=composer /usr/bin/composer /usr/local/bin/composer
RUN git clone --depth 1 --branch v26.09.3 https://github.com/BookStackApp/BookStack.git /bookstack \
    && test "$(git -C /bookstack rev-parse HEAD)" = bf680915b6dbaf93eee5234ec72dc33bc5abafbf
WORKDIR /bookstack
RUN COMPOSER_ALLOW_SUPERUSER=1 composer install --no-dev --no-interaction --no-scripts --prefer-dist
COPY check-schema.php capture-baseline.php run-permission-scenarios.php /fixture/
CMD ["sh", "-ec", "php artisan migrate --force && exec php artisan serve --host=0.0.0.0 --port=8080"]
